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
    /// When Microsoft uploaded it, like `2026-03-10 06:30:51`.
    pub uploaded: Option<String>,
    pub image_url: String,
    /// The 4K file in `images\`, once someone asked for it.
    pub file: Option<String>,
    pub bytes: u64,
    pub favorite: bool,
    pub recent: bool,
    pub haystack: String,
}

/// The numbers are stored in `meta`.
#[derive(Clone, Copy, PartialEq)]
pub enum Order {
    Arrival = 0,
    Newest = 1,
    Oldest = 2,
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
                 favorite INTEGER NOT NULL DEFAULT 0,
                 uploaded TEXT
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
        )
        .map_err(text)?;
        // Vaults from version 1.0 have no upload dates. The window and the daily task may both
        // get here at once, so an error only counts if the column is still missing afterwards.
        let dated = || db.prepare("SELECT uploaded FROM photos LIMIT 0").is_ok();
        if !dated()
            && let Err(e) = db.execute_batch("ALTER TABLE photos ADD COLUMN uploaded TEXT")
            && !dated()
        {
            return Err(text(e));
        }
        Ok(Self(db))
    }

    /// Returns false when the photo is already known.
    pub fn discover(&self, p: &Found, first_fill: bool) -> Result<bool> {
        self.0
            .execute(
                "INSERT INTO photos (id, place, title, story, credit, image_url, portrait_url, first_fill, added)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, unixepoch()) ON CONFLICT (id) DO NOTHING",
                params![p.id, p.place, p.title, p.story, p.credit, p.image_url, p.portrait_url, first_fill],
            )
            .map(|rows| rows == 1)
            .map_err(text)
    }

    /// Records the 4K file. It leaves `added` alone, so the photo keeps its place in the grid.
    pub fn saved(&self, id: &str, file: &str, bytes: u64, uploaded: Option<&str>) -> Result<()> {
        self.run(
            "UPDATE photos SET file = ?2, bytes = ?3, uploaded = COALESCE(?4, uploaded) WHERE id = ?1",
            params![id, file, bytes as i64, uploaded],
        )
    }

    /// Photos without an upload date, as pairs of id and URL.
    pub fn undated(&self) -> Result<Vec<(String, String)>> {
        let mut q = self
            .0
            .prepare("SELECT id, image_url FROM photos WHERE uploaded IS NULL")
            .map_err(text)?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(text)?;
        rows.collect::<rusqlite::Result<_>>().map_err(text)
    }

    pub fn set_uploaded(&self, id: &str, uploaded: &str) -> Result<()> {
        self.run("UPDATE photos SET uploaded = ?2 WHERE id = ?1", params![id, uploaded])
    }

    pub fn set_favorite(&self, id: &str, on: bool) -> Result<()> {
        self.run("UPDATE photos SET favorite = ?2 WHERE id = ?1", params![id, on])
    }

    pub fn photos(&self, order: Order) -> Result<Vec<Photo>> {
        // Version 1.0 left `added` empty until a photo was downloaded.
        let order = match order {
            // Later arrivals come first. First-fill photos keep arrival order, so the
            // grid grows at the end and does not shift while the fill is running.
            Order::Arrival => "first_fill, IFNULL(CASE first_fill WHEN 0 THEN -added ELSE added END, unixepoch()), seq",
            Order::Newest => "uploaded IS NULL, uploaded DESC, seq",
            Order::Oldest => "uploaded IS NULL, uploaded, seq",
        };
        let mut q = self
            .0
            .prepare(&format!(
                "SELECT id, place, title, story, credit, file, bytes, favorite,
                        first_fill = 0 AND IFNULL(added, 0) > unixepoch() - 14 * 86400, uploaded, image_url
                 FROM photos ORDER BY {order}"
            ))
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
                    uploaded: r.get(9)?,
                    image_url: r.get(10)?,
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
    fn keeps_one_copy_and_its_place_in_the_grid() {
        let dir = std::env::temp_dir().join(format!("spotlight-vault-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir).unwrap();
        assert!(db.discover(&found("DS_One"), true).unwrap());
        assert!(!db.discover(&found("DS_One"), true).unwrap());
        assert!(!db.discover(&found("ds_one"), false).unwrap());
        db.set_favorite("DS_One", true).unwrap();
        let photos = db.photos(Order::Arrival).unwrap();
        assert!(photos.len() == 1 && photos[0].favorite && !photos[0].recent && photos[0].file.is_none());
        assert!(photos[0].haystack.contains("cafe in malaga"));

        db.discover(&found("DS_Two"), false).unwrap();
        db.saved("DS_One", "one.jpg", 5, None).unwrap();
        let photos = db.photos(Order::Arrival).unwrap();
        assert!(photos[0].id == "DS_Two" && photos[0].recent);
        assert!(photos[1].file.as_deref() == Some("one.jpg") && !photos[1].recent);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn upgrades_a_1_0_vault_and_sorts_by_upload_date() {
        let dir = std::env::temp_dir().join(format!("spotlight-vault-dates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir).unwrap();
        db.discover(&found("waiting"), false).unwrap();
        db.0.execute_batch("UPDATE photos SET added = NULL; ALTER TABLE photos DROP COLUMN uploaded").unwrap();
        drop(db);

        let db = Db::open(&dir).unwrap();
        let waiting = db.photos(Order::Arrival).unwrap();
        assert!(waiting.len() == 1 && !waiting[0].recent, "a photo 1.0 never downloaded is shown");
        db.run("DELETE FROM photos", []).unwrap();
        for (id, uploaded) in [
            ("undated", None),
            ("old", Some("2025-06-19 08:00:00")),
            ("new", Some("2026-08-10 08:00:00")),
            ("middle", Some("2025-12-09 08:00:00")),
        ] {
            db.discover(&found(id), true).unwrap();
            db.saved(id, "a.jpg", 5, uploaded).unwrap();
        }
        let ids = |order| db.photos(order).unwrap().into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(Order::Arrival), ["undated", "old", "new", "middle"]);
        assert_eq!(ids(Order::Newest), ["new", "middle", "old", "undated"]);
        assert_eq!(ids(Order::Oldest), ["old", "middle", "new", "undated"]);

        assert_eq!(db.undated().unwrap().len(), 1);
        db.set_uploaded("undated", "2025-01-01 08:00:00").unwrap();
        assert!(db.undated().unwrap().is_empty());
        assert_eq!(ids(Order::Oldest)[0], "undated");

        db.saved("new", "a.jpg", 5, None).unwrap();
        assert_eq!(ids(Order::Newest)[0], "new", "a missing date does not erase a known one");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
