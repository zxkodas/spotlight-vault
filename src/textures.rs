use crate::fetch;
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(30);

pub struct Request {
    pub key: String,
    pub path: PathBuf,
    /// Full-size photo to make the preview from when `path` is missing.
    pub source: Option<PathBuf>,
    /// Where to download that photo when `source` is missing too.
    pub url: Option<String>,
    pub fit: [u32; 2],
}

pub enum Slot {
    Ready(TextureHandle),
    Failed(Instant),
}

#[derive(Default)]
struct Wanted {
    stack: Vec<Request>,
    busy: HashSet<String>,
}

/// Loads images in the background and keeps only the most recently shown ones.
pub struct Textures {
    wanted: Arc<(Mutex<Wanted>, Condvar)>,
    results: Receiver<(String, Option<ColorImage>)>,
    slots: HashMap<String, (Slot, u64)>,
    capacity: usize,
    frame: u64,
}

impl Textures {
    pub fn new(ctx: &Context, workers: usize, capacity: usize) -> Self {
        let wanted = Arc::new((Mutex::new(Wanted::default()), Condvar::new()));
        let (send, results) = channel();
        for _ in 0..workers {
            let (wanted, send, ctx) = (wanted.clone(), send.clone(), ctx.clone());
            std::thread::spawn(move || load_loop(&wanted, &send, &ctx));
        }
        Self { wanted, results, slots: HashMap::new(), capacity, frame: 0 }
    }

    pub fn begin_frame(&mut self, ctx: &Context) {
        self.frame += 1;
        while let Ok((key, image)) = self.results.try_recv() {
            let slot = image.map_or_else(|| Slot::Failed(Instant::now()), |image| {
                Slot::Ready(ctx.load_texture(&key, image, TextureOptions::LINEAR))
            });
            self.slots.insert(key, (slot, self.frame));
        }
    }

    pub fn get(&mut self, key: &str) -> Option<&Slot> {
        let (slot, used) = self.slots.get_mut(key)?;
        *used = self.frame;
        Some(slot)
    }

    /// Replaces the waiting list, so fast scrolling never loads photos that are already off screen.
    /// The last request is loaded first. A failed one is tried again after a while.
    pub fn want(&mut self, requests: Vec<Request>) {
        let (lock, wake) = &*self.wanted;
        let mut wanted = lock.lock().unwrap();
        wanted.stack = requests;
        let Wanted { stack, busy } = &mut *wanted;
        stack.retain(|r| {
            !busy.contains(&r.key)
                && match self.slots.get(&r.key) {
                    None => true,
                    Some((Slot::Failed(at), _)) => at.elapsed() >= RETRY,
                    Some((Slot::Ready(_), _)) => false,
                }
        });
        wake.notify_all();
        drop(wanted);

        if self.slots.len() > self.capacity {
            let mut ages: Vec<u64> = self.slots.values().map(|(_, used)| *used).collect();
            ages.sort_unstable();
            let oldest_kept = ages[ages.len() - self.capacity];
            let frame = self.frame;
            self.slots.retain(|_, (_, used)| *used >= oldest_kept || *used == frame);
        }
    }

    /// Lets a failed image load again right away.
    pub fn retry(&mut self, key: &str) {
        if let Some((Slot::Failed(_), _)) = self.slots.get(key) {
            self.slots.remove(key);
        }
    }
}

fn load_loop(wanted: &(Mutex<Wanted>, Condvar), send: &Sender<(String, Option<ColorImage>)>, ctx: &Context) {
    let (lock, wake) = wanted;
    let agent = crate::api::agent();
    loop {
        let request = {
            let mut wanted = lock.lock().unwrap();
            loop {
                if let Some(request) = wanted.stack.pop() {
                    wanted.busy.insert(request.key.clone());
                    break request;
                }
                wanted = wake.wait(wanted).unwrap();
            }
        };
        let image = load(&request, &agent);
        let sent = send.send((request.key.clone(), image));
        lock.lock().unwrap().busy.remove(&request.key);
        if sent.is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn load(request: &Request, agent: &ureq::Agent) -> Option<ColorImage> {
    let photo = open(&request.path).or_else(|| {
        let photo = request
            .source
            .as_ref()
            .and_then(|path| open(path))
            .or_else(|| Some(fetch::download(agent, request.url.as_ref()?).ok()?.photo))?;
        fetch::save_preview(&photo, &request.path).ok()?;
        open(&request.path)
    })?;
    let [w, h] = request.fit;
    let photo = if photo.width() > w || photo.height() > h {
        photo.resize(w, h, image::imageops::FilterType::Triangle)
    } else {
        photo
    };
    let rgb = photo.into_rgb8();
    Some(ColorImage::from_rgb([rgb.width() as usize, rgb.height() as usize], rgb.as_raw()))
}

fn open(path: &Path) -> Option<image::DynamicImage> {
    image::load_from_memory(&std::fs::read(path).ok()?).ok()
}
