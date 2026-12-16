use crate::api::Found;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::Duration;

pub struct Db(Connection);

#[derive(Clone)]
pub struct Photo {
    pub id: String,
    pub place: String,
    pub title: String,
    pub story: String,
    pub credit: String,
    pub file: String,
    pub bytes: u64,
    pub favorite: bool,
    pub recent: bool,
    pub haystack: String,
}

pub struct Job {
    pub id: String,
    pub place: String,
    pub url: String,
}

type Result<T> = std::result::Result<T, String>;

fn text(e: rusqlite::Error) -> String {
    format!("vault.db: {e}")
}

impl Db {
    pub fn open(root: &Path) -> Result<Self> {
        let db = Connection::open(root.join("vault.db")).map_err(text)?;
        db.busy_timeout(Duration::from_secs(10)).map_err(text)?;
        // WAL lets the window keep reading while the daily task writes.
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS photos (
                 seq INTEGER PRIMARY KEY,
                 id TEXT NOT NULL UNIQUE COLLATE NOCASE,
                 place TEXT NOT NULL, title TEXT NOT NULL, story TEXT NOT NULL, credit TEXT NOT NULL,
                 image_url TEXT NOT NULL, portrait_url TEXT NOT NULL,
                 first_fill INTEGER NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 file TEXT, bytes INTEGER NOT NULL DEFAULT 0, added INTEGER,
                 favorite INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
        )
        .map_err(text)?;
        Ok(Self(db))
    }

    /// Returns false when the photo is already known.
    pub fn discover(&self, p: &Found, first_fill: bool) -> Result<bool> {
        self.0
            .execute(
                "INSERT INTO photos (id, place, title, story, credit, image_url, portrait_url, first_fill)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (id) DO NOTHING",
                params![p.id, p.place, p.title, p.story, p.credit, p.image_url, p.portrait_url, first_fill],
            )
            .map(|rows| rows == 1)
            .map_err(text)
    }

    /// Photos that were found but not downloaded yet, for example after a pause.
    pub fn pending(&self) -> Result<Vec<Job>> {
        let mut q = self
            .0
            .prepare("SELECT id, place, image_url FROM photos WHERE file IS NULL AND attempts < 10 ORDER BY seq")
            .map_err(text)?;
        let rows = q
            .query_map([], |r| Ok(Job { id: r.get(0)?, place: r.get(1)?, url: r.get(2)? }))
            .map_err(text)?;
        rows.collect::<rusqlite::Result<_>>().map_err(text)
    }

    pub fn saved(&self, id: &str, file: &str, bytes: u64) -> Result<()> {
        self.run(
            "UPDATE photos SET file = ?2, bytes = ?3, added = unixepoch() WHERE id = ?1",
            params![id, file, bytes as i64],
        )
    }

    pub fn failed(&self, id: &str) -> Result<()> {
        self.run("UPDATE photos SET attempts = attempts + 1 WHERE id = ?1", params![id])
    }

    pub fn download_again(&self, id: &str) -> Result<()> {
        self.run("UPDATE photos SET file = NULL, attempts = 0 WHERE id = ?1", params![id])
    }

    pub fn set_favorite(&self, id: &str, on: bool) -> Result<()> {
        self.run("UPDATE photos SET favorite = ?2 WHERE id = ?1", params![id, on])
    }

    /// Later arrivals come first. First-fill photos keep arrival order, so the
    /// grid grows at the end and does not shift while the fill is running.
    pub fn photos(&self) -> Result<Vec<Photo>> {
        let mut q = self
            .0
            .prepare(
                "SELECT id, place, title, story, credit, file, bytes, favorite,
                        first_fill = 0 AND added > unixepoch() - 14 * 86400
                 FROM photos WHERE file IS NOT NULL
                 ORDER BY first_fill, CASE first_fill WHEN 0 THEN -added ELSE added END, seq",
            )
            .map_err(text)?;
        let rows = q
            .query_map([], |r| {
                let (place, title, story): (String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?);
                Ok(Photo {
                    haystack: fold(&format!("{place}\n{title}\n{story}")),
                    id: r.get(0)?,
                    credit: r.get(4)?,
                    file: r.get(5)?,
                    bytes: r.get::<_, i64>(6)? as u64,
                    favorite: r.get(7)?,
                    recent: r.get(8)?,
                    place,
                    title,
                    story,
                })
            })
            .map_err(text)?;
        rows.collect::<rusqlite::Result<_>>().map_err(text)
    }

    pub fn meta(&self, key: &str) -> Result<u32> {
        self.0
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map(|v| v.unwrap_or(0))
            .map_err(text)
    }

    pub fn set_meta(&self, key: &str, value: u32) -> Result<()> {
        self.run("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)", params![key, value])
    }

    pub fn local_time(&self) -> String {
        self.0
            .query_row("SELECT datetime('now', 'localtime')", [], |r| r.get(0))
            .unwrap_or_default()
    }

    fn run(&self, sql: &str, args: impl rusqlite::Params) -> Result<()> {
        self.0.execute(sql, args).map(|_| ()).map_err(text)
    }
}

/// Lowercases and drops common accents, so "cafe" finds "Café".
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
            'í' | 'ì' | 'î' | 'ï' | 'ī' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => 'o',
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            '’' => '\'',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(id: &str) -> Found {
        Found {
            id: id.into(),
            place: "Café in Málaga".into(),
            title: "t".into(),
            story: "s".into(),
            credit: "c".into(),
            image_url: "https://x.test/a.jpg".into(),
            portrait_url: String::new(),
        }
    }

    #[test]
    fn keeps_one_copy_and_resumes_pending() {
        let dir = std::env::temp_dir().join(format!("spotlight-vault-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir).unwrap();
        assert!(db.discover(&found("DS_One"), true).unwrap());
        assert!(!db.discover(&found("DS_One"), true).unwrap());
        assert!(!db.discover(&found("ds_one"), false).unwrap());
        assert_eq!(db.pending().unwrap().len(), 1);
        assert!(db.photos().unwrap().is_empty());

        db.saved("DS_One", "one.jpg", 5).unwrap();
        db.set_favorite("DS_One", true).unwrap();
        assert!(db.pending().unwrap().is_empty());
        let photos = db.photos().unwrap();
        assert!(photos[0].favorite && !photos[0].recent);
        assert!(photos[0].haystack.contains("cafe in malaga"));

        db.discover(&found("DS_Two"), false).unwrap();
        db.saved("DS_Two", "two.jpg", 5).unwrap();
        let photos = db.photos().unwrap();
        assert!(photos[0].id == "DS_Two" && photos[0].recent);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
