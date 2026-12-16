use crate::api;
use crate::db::Db;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const COUNTRIES: [&str; 10] = ["US", "GB", "JP", "DE", "AU", "BR", "CA", "IN", "FR", "ES"];
const DRY_LIMIT: u32 = 40;
const FILL_REQUESTS: u32 = 3000;
const TOP_UP_REQUESTS: u32 = 100;
const PACE: Duration = Duration::from_secs(1);
const DATE_WORKERS: usize = 3;
const MAX_BYTES: u64 = 60 << 20;
const LOCK: &str = "fetch.lock";
const STOP: &str = "fetch.stop";

#[derive(Clone, Default, Debug)]
pub struct Progress {
    pub first_fill: bool,
    pub requests: u32,
    pub added: u32,
    pub stopped: bool,
}

/// A full photo that arrived complete.
pub struct Full {
    pub photo: DynamicImage,
    bytes: Vec<u8>,
    uploaded: Option<String>,
}

pub fn images_dir(root: &Path) -> PathBuf {
    root.join("images")
}

pub fn thumb_path(root: &Path, id: &str) -> PathBuf {
    root.join("thumbs").join(format!("{}.jpg", clean(id, 120)))
}

/// Continues the first fill until it is complete, and does a short top-up after that.
/// It saves only what the API says about each photo. The window downloads the photos themselves.
pub fn run(
    root: &Path,
    limit: Option<u32>,
    stop: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<Progress, String> {
    fs::create_dir_all(root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    let lock = File::create(root.join(LOCK)).map_err(|e| format!("cannot create {LOCK}: {e}"))?;
    // An open window probes this lock for a moment, so one refusal is not proof of another fetch.
    if !(0..5).any(|_| lock.try_lock().is_ok() || { std::thread::sleep(Duration::from_millis(80)); false }) {
        return Err("another fetch is already running".into());
    }
    let _ = fs::remove_file(root.join(STOP));

    let db = Db::open(root)?;
    let mut progress = Progress { first_fill: db.meta("fill_done")? == 0, ..Default::default() };
    report(progress.clone());
    search(root, &db, limit, stop, &mut progress, report)?;
    progress.stopped = stop.load(Relaxed) || fs::remove_file(root.join(STOP)).is_ok();
    Ok(progress)
}

/// True while any fetch runs on this vault, including the daily task.
pub fn running(root: &Path) -> bool {
    File::open(root.join(LOCK)).is_ok_and(|lock| lock.try_lock().is_err())
}

/// Asks a fetch in another process to pause.
pub fn pause_other(root: &Path) -> Result<(), String> {
    File::create(root.join(STOP)).map(|_| ()).map_err(|e| e.to_string())
}

fn search(
    root: &Path,
    db: &Db,
    limit: Option<u32>,
    stop: &AtomicBool,
    progress: &mut Progress,
    report: &dyn Fn(Progress),
) -> Result<(), String> {
    let first_fill = progress.first_fill;
    let agent = api::agent();
    let mut dry = [0; COUNTRIES.len()];
    let mut requests = 0;
    if first_fill {
        requests = db.meta("fill_requests")?;
        for (count, country) in dry.iter_mut().zip(COUNTRIES) {
            *count = db.meta(&format!("dry_{country}"))?;
        }
    }
    let total = if first_fill { FILL_REQUESTS } else { TOP_UP_REQUESTS };
    let mut next = requests as usize;
    let mut errors = 0;

    while requests < total {
        // Returning here leaves the first fill unfinished, so the next fetch carries on with it.
        if stop.load(Relaxed) || root.join(STOP).exists() || limit.is_some_and(|limit| progress.added >= limit) {
            return Ok(());
        }
        let turn = (0..COUNTRIES.len())
            .map(|k| (next + k) % COUNTRIES.len())
            .find(|&i| !first_fill || dry[i] < DRY_LIMIT);
        let Some(i) = turn else { break };
        next = i + 1;
        let started = Instant::now();

        match api::request(&agent, COUNTRIES[i]) {
            Ok(found) => {
                errors = 0;
                requests += 1;
                let mut fresh = 0;
                for p in found {
                    if !db.discover(&p, first_fill)? {
                        continue;
                    }
                    fresh += 1;
                    // A date that does not arrive is looked up again when the window sorts by date.
                    let date = agent.head(&p.image_url).call().ok().and_then(|r| api::upload_date(&r));
                    if let Some(date) = date {
                        db.set_uploaded(&p.id, &date)?;
                    }
                }
                dry[i] = if fresh == 0 { dry[i] + 1 } else { 0 };
                if first_fill {
                    db.set_meta("fill_requests", requests)?;
                    db.set_meta(&format!("dry_{}", COUNTRIES[i]), dry[i])?;
                }
                progress.requests = requests;
                progress.added += fresh;
                report(progress.clone());
                pause(stop, PACE.saturating_sub(started.elapsed()));
            }
            Err(e) => {
                errors += 1;
                append_log(root, &db.local_time(), &format!("request failed: {e}"));
                if errors == 5 {
                    return Err(format!("Microsoft's server did not answer five times in a row ({e})"));
                }
                pause(stop, Duration::from_secs(1 << errors));
            }
        }
    }
    if first_fill {
        db.set_meta("fill_done", 1)?;
    }
    Ok(())
}

fn pause(stop: &AtomicBool, time: Duration) {
    let end = Instant::now() + time;
    while !stop.load(Relaxed) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50).min(time));
    }
}

/// Dates the photos that have none, such as those from version 1.0. It only asks for the headers of each photo.
pub fn look_up_dates(root: &Path) -> Result<(), String> {
    let db = Db::open(root)?;
    let photos = Mutex::new(db.undated()?);
    let db = Mutex::new(db);
    let agent = api::agent();
    let unanswered = AtomicU32::new(0);
    let next = || photos.lock().unwrap().pop();
    std::thread::scope(|s| {
        let work = || -> Result<(), String> {
            while let Some((id, url)) = next() {
                match agent.head(&url).call() {
                    Ok(response) => {
                        unanswered.store(0, Relaxed);
                        if let Some(date) = api::upload_date(&response) {
                            db.lock().unwrap().set_uploaded(&id, &date)?;
                        }
                    }
                    // The server no longer has this photo, so it stays undated.
                    Err(ureq::Error::StatusCode(_)) => unanswered.store(0, Relaxed),
                    Err(e) => {
                        if unanswered.fetch_add(1, Relaxed) >= 4 {
                            photos.lock().unwrap().clear();
                            return Err(format!("Microsoft's server did not answer ({e})"));
                        }
                    }
                }
            }
            Ok(())
        };
        let workers: Vec<_> = (0..DATE_WORKERS).map(|_| s.spawn(work)).collect();
        workers.into_iter().try_for_each(|w| w.join().unwrap())
    })
}

/// Downloads a full photo into memory. The image server has no smaller version of it.
pub fn download(agent: &ureq::Agent, url: &str) -> Result<Full, String> {
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let uploaded = api::upload_date(&response);
    let expected = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    Ok(Full { photo: check(&bytes, expected)?, bytes, uploaded })
}

/// Downloads the 4K file into `images\`. Returns its name and its size in bytes.
pub fn save_full(root: &Path, id: &str, place: &str, url: &str) -> Result<(String, u64), String> {
    let full = download(&api::agent(), url)?;
    let (file, bytes) = (file_name(place, id), full.bytes.len() as u64);
    write_whole(&images_dir(root).join(&file), &full.bytes)?;
    Db::open(root)?.saved(id, &file, bytes, full.uploaded.as_deref())?;
    Ok((file, bytes))
}

/// Writes to a `.part` file first, so a crash or a full disk never leaves half a photo behind.
fn write_whole(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let partial = target.with_extension("part");
    target
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&partial, bytes))
        .and_then(|()| fs::rename(&partial, target))
        .map_err(|e| format!("cannot write {}: {e}", target.display()))
}

/// The API sends no checksums, so a photo must be complete and decode cleanly.
fn check(bytes: &[u8], expected: Option<usize>) -> Result<DynamicImage, String> {
    match expected {
        Some(n) if n != bytes.len() => return Err(format!("got {} of {n} bytes", bytes.len())),
        None if !bytes.ends_with(&[0xFF, 0xD9]) => return Err("the file is cut off".into()),
        _ => {}
    }
    let photo = image::load_from_memory_with_format(bytes, ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    if photo.width() < 1920 {
        return Err(format!("only {}x{} pixels", photo.width(), photo.height()));
    }
    Ok(photo)
}

/// The preview is all the app keeps of most photos, so it is large enough to fill the window.
pub fn save_preview(photo: &DynamicImage, path: &Path) -> Result<(), String> {
    let mut jpg = Vec::new();
    photo
        .resize_to_fill(1280, 720, FilterType::Triangle)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
        .map_err(|e| e.to_string())?;
    write_whole(path, &jpg)
}

fn file_name(place: &str, id: &str) -> String {
    format!("{} ({}).jpg", clean(place, 100), clean(id, 80))
}

/// Removes characters Windows does not allow in file names.
fn clean(s: &str, max: usize) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s: String = s.chars().take(max).collect();
    let s = s.trim_matches(|c| c == ' ' || c == '.');
    if s.is_empty() { "photo".into() } else { s.into() }
}

/// Removes what downloads left behind when the app was closed in the middle of them.
pub fn remove_partial_files(root: &Path) {
    for dir in [images_dir(root), root.join("thumbs")] {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "part") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn append_log(root: &Path, time: &str, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(root.join("fetch.log")) {
        let _ = writeln!(f, "{time}  {line}");
    }
    println!("{time}  {line}");
}

pub fn run_headless(root: &Path, limit: Option<u32>) -> Result<(), String> {
    let result = run(root, limit, &AtomicBool::new(false), &|_| {});
    let time = Db::open(root).map(|db| db.local_time()).unwrap_or_default();
    let line = match &result {
        Ok(p) => format!(
            "{}: {} photos added, {} requests",
            if p.first_fill { "first fill" } else { "top-up" },
            p.added,
            p.requests
        ),
        Err(e) => format!("stopped: {e}"),
    };
    append_log(root, &time, &line);
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe_on_windows() {
        assert_eq!(
            file_name("Peyto Lake, Canada: \"blue\"?", "DS_Peyto"),
            "Peyto Lake, Canada blue (DS_Peyto).jpg"
        );
        assert_eq!(file_name("Café de Ávila…", "a/b"), "Café de Ávila… (a b).jpg");
        assert_eq!(file_name("...", ""), "photo (photo).jpg");
        assert!(file_name(&"é".repeat(500), &"x".repeat(500)).chars().count() < 200);
    }

    #[test]
    fn rejects_incomplete_or_small_photos() {
        let mut jpg = Vec::new();
        DynamicImage::new_rgb8(1920, 1080)
            .write_to(&mut std::io::Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .unwrap();
        assert!(check(&jpg, Some(jpg.len())).is_ok());
        assert!(check(&jpg, None).is_ok());
        assert!(check(&jpg[..jpg.len() / 2], Some(jpg.len())).is_err());
        assert!(check(&jpg[..jpg.len() / 2], None).is_err());
        assert!(check(b"<html>not a photo</html>", Some(24)).is_err());

        let mut small = Vec::new();
        DynamicImage::new_rgb8(640, 360)
            .write_to(&mut std::io::Cursor::new(&mut small), ImageFormat::Jpeg)
            .unwrap();
        assert!(check(&small, Some(small.len())).is_err());
    }
}
