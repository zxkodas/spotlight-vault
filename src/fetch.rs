use crate::api;
use crate::db::{Db, Job};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const COUNTRIES: [&str; 10] = ["US", "GB", "JP", "DE", "AU", "BR", "CA", "IN", "FR", "ES"];
const DRY_LIMIT: u32 = 40;
const FILL_REQUESTS: u32 = 3000;
const TOP_UP_REQUESTS: u32 = 100;
const PACE: Duration = Duration::from_secs(1);
const WORKERS: usize = 3;
const MAX_BYTES: u64 = 60 << 20;
const LOCK: &str = "fetch.lock";
const STOP: &str = "fetch.stop";

#[derive(Clone, Default, Debug)]
pub struct Progress {
    pub first_fill: bool,
    pub requests: u32,
    pub added: u32,
    pub waiting: usize,
    pub failed: u32,
    pub stopped: bool,
}

struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
}

struct Shared<'a> {
    root: &'a Path,
    db: Mutex<Db>,
    queue: Mutex<Queue>,
    wake: Condvar,
    progress: Mutex<Progress>,
    stop: &'a AtomicBool,
    limit: Option<u32>,
    halt: AtomicBool,
    report: &'a (dyn Fn(Progress) + Sync),
}

impl Shared<'_> {
    fn halted(&self) -> bool {
        self.stop.load(Relaxed) || self.halt.load(Relaxed)
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        let waiting = self.queue.lock().unwrap().jobs.len();
        let mut p = self.progress.lock().unwrap();
        change(&mut p);
        p.waiting = waiting;
        (self.report)(p.clone());
    }

    fn pause(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.halted() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50).min(time));
        }
    }
}

pub fn images_dir(root: &Path) -> PathBuf {
    root.join("images")
}

pub fn thumb_path(root: &Path, id: &str) -> PathBuf {
    root.join("thumbs").join(format!("{}.jpg", clean(id, 120)))
}

/// Continues the first fill until it is complete, and does a short top-up after that.
pub fn run(
    root: &Path,
    limit: Option<u32>,
    stop: &AtomicBool,
    report: &(dyn Fn(Progress) + Sync),
) -> Result<Progress, String> {
    for dir in [images_dir(root), root.join("thumbs")] {
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let lock = File::create(root.join(LOCK)).map_err(|e| format!("cannot create {LOCK}: {e}"))?;
    // An open window probes this lock for a moment, so one refusal is not proof of another fetch.
    if !(0..5).any(|_| lock.try_lock().is_ok() || { std::thread::sleep(Duration::from_millis(80)); false }) {
        return Err("another fetch is already running".into());
    }
    let _ = fs::remove_file(root.join(STOP));
    remove_partial_files(root);

    let db = Db::open(root)?;
    let first_fill = db.meta("fill_done")? == 0;
    let jobs = db.pending()?.into();
    let shared = Shared {
        root,
        db: Mutex::new(db),
        queue: Mutex::new(Queue { jobs, closed: false }),
        wake: Condvar::new(),
        progress: Mutex::new(Progress { first_fill, ..Default::default() }),
        stop,
        limit,
        halt: AtomicBool::new(false),
        report,
    };
    shared.update(|_| {});

    let agent = api::agent();
    let outcome = std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| download_worker(&shared, &agent));
        }
        let outcome = search(&shared, &agent, first_fill);
        shared.queue.lock().unwrap().closed = true;
        shared.wake.notify_all();
        outcome
    });
    outcome?;
    let mut progress = shared.progress.into_inner().unwrap();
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

fn search(shared: &Shared, agent: &ureq::Agent, first_fill: bool) -> Result<(), String> {
    let mut dry = [0; COUNTRIES.len()];
    let mut requests = 0;
    if first_fill {
        let db = shared.db.lock().unwrap();
        requests = db.meta("fill_requests")?;
        for (count, country) in dry.iter_mut().zip(COUNTRIES) {
            *count = db.meta(&format!("dry_{country}"))?;
        }
    }
    let total = if first_fill { FILL_REQUESTS } else { TOP_UP_REQUESTS };
    let mut next = requests as usize;
    let mut errors = 0;

    while requests < total && !shared.halted() {
        let turn = (0..COUNTRIES.len())
            .map(|k| (next + k) % COUNTRIES.len())
            .find(|&i| !first_fill || dry[i] < DRY_LIMIT);
        let Some(i) = turn else { break };
        next = i + 1;
        let started = Instant::now();
        if shared.root.join(STOP).exists() {
            shared.halt.store(true, Relaxed);
            break;
        }

        match api::request(agent, COUNTRIES[i]) {
            Ok(found) => {
                errors = 0;
                requests += 1;
                let mut fresh = Vec::new();
                {
                    let db = shared.db.lock().unwrap();
                    for p in found {
                        if db.discover(&p, first_fill)? {
                            fresh.push(Job { id: p.id, place: p.place, url: p.image_url });
                        }
                    }
                    dry[i] = if fresh.is_empty() { dry[i] + 1 } else { 0 };
                    if first_fill {
                        db.set_meta("fill_requests", requests)?;
                        db.set_meta(&format!("dry_{}", COUNTRIES[i]), dry[i])?;
                    }
                }
                shared.queue.lock().unwrap().jobs.extend(fresh);
                shared.wake.notify_all();
                shared.update(|p| p.requests = requests);
                shared.pause(PACE.saturating_sub(started.elapsed()));
            }
            Err(e) => {
                errors += 1;
                log(shared, &format!("request failed: {e}"));
                if errors == 5 {
                    return Err(format!("Microsoft's server did not answer five times in a row ({e})"));
                }
                shared.pause(Duration::from_secs(1 << errors));
            }
        }
    }
    if first_fill && !shared.halted() {
        shared.db.lock().unwrap().set_meta("fill_done", 1)?;
    }
    Ok(())
}

fn download_worker(shared: &Shared, agent: &ureq::Agent) {
    while let Some(job) = next_job(shared) {
        let result = download(agent, shared.root, &job).and_then(|(file, bytes)| {
            shared.db.lock().unwrap().saved(&job.id, &file, bytes)
        });
        match result {
            Ok(()) => shared.update(|p| {
                p.added += 1;
                if shared.limit.is_some_and(|limit| p.added >= limit) {
                    shared.halt.store(true, Relaxed);
                }
            }),
            Err(e) => {
                log(shared, &format!("{} failed: {e}", job.id));
                let _ = shared.db.lock().unwrap().failed(&job.id);
                shared.update(|p| p.failed += 1);
            }
        }
    }
}

fn next_job(shared: &Shared) -> Option<Job> {
    let mut queue = shared.queue.lock().unwrap();
    loop {
        if shared.halted() {
            return None;
        }
        if let Some(job) = queue.jobs.pop_front() {
            return Some(job);
        }
        if queue.closed {
            return None;
        }
        queue = shared.wake.wait_timeout(queue, Duration::from_millis(200)).unwrap().0;
    }
}

fn download(agent: &ureq::Agent, root: &Path, job: &Job) -> Result<(String, u64), String> {
    let mut response = agent.get(&job.url).call().map_err(|e| e.to_string())?;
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
    let photo = check(&bytes, expected)?;

    let file = file_name(&job.place, &job.id);
    let target = images_dir(root).join(&file);
    let partial = target.with_extension("part");
    fs::write(&partial, &bytes).map_err(|e| format!("cannot write {}: {e}", partial.display()))?;
    save_thumb(&photo, &thumb_path(root, &job.id))?;
    fs::rename(&partial, &target).map_err(|e| format!("cannot write {}: {e}", target.display()))?;
    Ok((file, bytes.len() as u64))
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

pub fn save_thumb(photo: &DynamicImage, path: &Path) -> Result<(), String> {
    photo
        .resize_to_fill(480, 270, FilterType::Triangle)
        .to_rgb8()
        .save_with_format(path, ImageFormat::Jpeg)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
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

fn remove_partial_files(root: &Path) {
    for entry in fs::read_dir(images_dir(root)).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|e| e == "part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn log(shared: &Shared, line: &str) {
    let time = shared.db.lock().unwrap().local_time();
    append_log(shared.root, &time, line);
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
            "{}: {} photos added, {} failed, {} requests",
            if p.first_fill { "first fill" } else { "top-up" },
            p.added,
            p.failed,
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
