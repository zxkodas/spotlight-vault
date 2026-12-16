use crate::api;
use crate::db::{Db, Order, Photo, fold};
use crate::fetch::{self, Progress};
use crate::textures::{Request, Slot, Textures};
use crate::win;
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Color32, Context, CornerRadius, CursorIcon, FontData,
    FontDefinitions, FontFamily, FontId, Frame, Key, Layout, Margin, Panel, Pos2, Rect, Response, RichText, Role,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextStyle, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

// Neutral greys keep the surroundings from tinting how a photo looks.
const WALL: Color32 = Color32::from_rgb(17, 17, 17);
const PANEL: Color32 = Color32::from_rgb(22, 22, 22);
const FIELD: Color32 = Color32::from_rgb(34, 34, 34);
const FIELD_HOVER: Color32 = Color32::from_rgb(48, 48, 48);
const TEXT: Color32 = Color32::from_rgb(222, 222, 222);
const QUIET: Color32 = Color32::from_rgb(163, 163, 163);
const AMBER: Color32 = Color32::from_rgb(240, 166, 58);
const AMBER_HOVER: Color32 = Color32::from_rgb(250, 187, 92);
const AMBER_PRESSED: Color32 = Color32::from_rgb(214, 143, 40);
const INK: Color32 = Color32::from_rgb(20, 16, 8);

const GAP: f32 = 3.0;
const CELL_WIDTH: f32 = 280.0;
const INFO_WIDTH: f32 = 340.0;
const ORDER_WIDTH: f32 = 130.0;
const DATING: &str = "Looking up when the photos were uploaded.";

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Favorites,
    New,
}

enum Event {
    Fetching(Progress),
    FetchEnded(Result<Progress, String>),
    Daily(Result<bool, String>),
    Dated(Result<(), String>),
    /// `saved` is the name and size of the 4K file, if the vault has it now.
    Saved { id: String, saved: Option<(String, u64)>, note: String },
}

/// A fetch in another process, such as the daily task.
#[derive(Clone, Copy, PartialEq)]
enum Elsewhere {
    Idle,
    Running,
    Pausing,
}

struct Fetch {
    stop: Arc<AtomicBool>,
    progress: Progress,
}

pub struct App {
    root: PathBuf,
    db: Db,
    photos: Vec<Photo>,
    shown: Vec<usize>,
    filter: Filter,
    order: Order,
    query: String,
    selected: usize,
    viewing: bool,
    grid_active: bool,
    scroll_to_selected: bool,
    columns: usize,
    page_rows: usize,
    keys: Vec<Key>,
    thumbs: Textures,
    large: Textures,
    send: Sender<Event>,
    events: Receiver<Event>,
    fetch: Option<Fetch>,
    elsewhere: Elsewhere,
    probed: Option<Instant>,
    fill_done: bool,
    daily: Option<bool>,
    note: String,
    noted: Instant,
    /// Photos whose 4K file is on its way.
    saving: HashSet<String>,
    /// Counts the clicks on Set as wallpaper, so a slow download cannot undo a later choice.
    wallpaper_turn: Arc<AtomicU32>,
    stale: bool,
    loaded: Instant,
}

pub fn run(root: PathBuf) -> Result<(), String> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Spotlight Vault")
            .with_icon(icon)
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([760.0, 480.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Spotlight Vault",
        options,
        Box::new(|cc| {
            style(&cc.egui_ctx);
            Ok(match App::new(&cc.egui_ctx, root) {
                Ok(app) => Box::new(app) as Box<dyn eframe::App>,
                Err(error) => Box::new(Broken(error)),
            })
        }),
    )
    .map_err(|e| e.to_string())
}

/// Shown when the vault itself cannot be opened.
struct Broken(String);

impl eframe::App for Broken {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        CentralPanel::default().frame(Frame::new().fill(WALL)).show(ui, |ui| {
            message(
                ui,
                "The vault could not be opened",
                &format!(
                    "{}\n\nCheck that the vault folder exists, is not read-only, and has free space. Then open the app again.",
                    self.0
                ),
            );
        });
    }
}

impl App {
    pub fn new(ctx: &Context, root: PathBuf) -> Result<Self, String> {
        let db = Db::open(&root)?;
        fetch::remove_partial_files(&root);
        let (send, events) = channel();
        let mut app = Self {
            fill_done: db.meta("fill_done")? == 1,
            photos: Vec::new(),
            shown: Vec::new(),
            filter: Filter::All,
            order: match db.meta("order")? {
                1 => Order::Newest,
                2 => Order::Oldest,
                _ => Order::Arrival,
            },
            query: String::new(),
            selected: 0,
            viewing: false,
            grid_active: true,
            scroll_to_selected: false,
            columns: 1,
            page_rows: 1,
            keys: Vec::new(),
            // Most of these wait for a download, so there are more of them than the PC needs for decoding.
            thumbs: Textures::new(ctx, 6, 160),
            large: Textures::new(ctx, 1, 4),
            send,
            events,
            fetch: None,
            elsewhere: Elsewhere::Idle,
            probed: None,
            daily: None,
            note: String::new(),
            noted: Instant::now(),
            saving: HashSet::new(),
            wallpaper_turn: Arc::default(),
            stale: false,
            loaded: Instant::now(),
            root,
            db,
        };
        app.reload();
        app.look_up_dates(ctx);
        app.in_background(ctx, |_| Event::Daily(Ok(win::daily_task_exists())));
        Ok(app)
    }

    fn in_background(&self, ctx: &Context, job: impl FnOnce(&PathBuf) -> Event + Send + 'static) {
        let (send, ctx, root) = (self.send.clone(), ctx.clone(), self.root.clone());
        std::thread::spawn(move || {
            let _ = send.send(job(&root));
            ctx.request_repaint();
        });
    }

    fn say(&mut self, note: impl Into<String>) {
        self.note = note.into();
        self.noted = Instant::now();
    }

    fn reload(&mut self) {
        let current = self.current().map(|p| p.id.clone());
        match self.db.photos(self.order) {
            Ok(photos) => self.photos = photos,
            Err(e) => self.say(format!("The photo list could not be read: {e}")),
        }
        self.stale = false;
        self.loaded = Instant::now();
        self.refilter_keeping(current);
    }

    fn refilter(&mut self) {
        let current = self.current().map(|p| p.id.clone());
        self.refilter_keeping(current);
    }

    fn refilter_keeping(&mut self, current: Option<String>) {
        let query = fold(&self.query);
        let words: Vec<&str> = query.split_whitespace().collect();
        self.shown = (0..self.photos.len())
            .filter(|&i| {
                let p = &self.photos[i];
                let in_filter = match self.filter {
                    Filter::All => true,
                    Filter::Favorites => p.favorite,
                    Filter::New => p.recent,
                };
                in_filter && words.iter().all(|w| p.haystack.contains(w))
            })
            .collect();
        self.selected = current
            .and_then(|id| self.shown.iter().position(|&i| self.photos[i].id == id))
            .unwrap_or(0);
    }

    fn sort_by(&mut self, order: Order, ctx: &Context) {
        self.order = order;
        if let Err(e) = self.db.set_meta("order", order as u32) {
            self.say(format!("The sort order was not saved: {e}."));
        }
        self.reload();
        self.back_to_top();
        self.look_up_dates(ctx);
    }

    fn look_up_dates(&mut self, ctx: &Context) {
        if self.order != Order::Arrival && self.photos.iter().any(|p| p.uploaded.is_none()) {
            self.say(DATING);
            self.in_background(ctx, |root| Event::Dated(fetch::look_up_dates(root)));
        }
    }

    fn back_to_top(&mut self) {
        self.selected = 0;
        self.scroll_to_selected = true;
    }

    #[cfg(test)]
    pub fn upload_dates(&self) -> Vec<Option<String>> {
        self.shown.iter().map(|&i| self.photos[i].uploaded.clone()).collect()
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.photos.len()
    }

    #[cfg(test)]
    pub fn first(&self) -> &Photo {
        &self.photos[self.shown[0]]
    }

    fn current(&self) -> Option<&Photo> {
        self.photos.get(*self.shown.get(self.selected)?)
    }

    fn start_fetch(&mut self, ctx: &Context) {
        let stop = Arc::new(AtomicBool::new(false));
        self.fetch = Some(Fetch {
            stop: stop.clone(),
            progress: Progress { first_fill: !self.fill_done, ..Default::default() },
        });
        self.note.clear();
        let (send, repaint) = (self.send.clone(), ctx.clone());
        self.in_background(ctx, move |root| {
            Event::FetchEnded(fetch::run(root, None, &stop, &|progress| {
                let _ = send.send(Event::Fetching(progress));
                repaint.request_repaint();
            }))
        });
    }

    fn handle_events(&mut self, ctx: &Context) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Fetching(progress) => {
                    if let Some(fetch) = &mut self.fetch {
                        self.stale |= progress.added != fetch.progress.added;
                        fetch.progress = progress;
                    }
                }
                Event::FetchEnded(result) => {
                    self.fetch = None;
                    self.stale = true;
                    self.fill_done = self.db.meta("fill_done").unwrap_or(0) == 1;
                    self.say(match result {
                        Err(e) => format!("Fetching stopped: {e}."),
                        Ok(p) if p.stopped => format!("Paused. {} added this time.", photos(p.added as usize)),
                        Ok(p) if p.first_fill => format!("First fill finished. {} added this time.", photos(p.added as usize)),
                        Ok(p) if p.added == 0 => "No new photos this time.".into(),
                        Ok(p) => format!("{} added.", photos(p.added as usize)),
                    });
                }
                Event::Daily(Ok(on)) => self.daily = Some(on),
                Event::Daily(Err(e)) => {
                    self.daily = Some(win::daily_task_exists());
                    self.say(format!("Windows did not change the daily task: {e}"));
                }
                Event::Dated(result) => {
                    match result {
                        Ok(()) if self.note == DATING => self.note.clear(),
                        Ok(()) => {}
                        Err(e) => self.say(format!("Some photos have no date yet: {e}.")),
                    }
                    self.stale = true;
                    if !self.viewing {
                        self.reload();
                        self.back_to_top();
                    }
                }
                Event::Saved { id, saved, note } => {
                    self.saving.remove(&id);
                    if let Some((file, bytes)) = saved {
                        self.thumbs.retry(&id);
                        self.large.retry(&key(&fetch::images_dir(&self.root).join(&file)));
                        if let Some(photo) = self.photos.iter_mut().find(|p| p.id == id) {
                            (photo.file, photo.bytes) = (Some(file), bytes);
                        }
                    }
                    if !note.is_empty() {
                        self.say(note);
                    }
                }
            }
        }
        self.probe_elsewhere(ctx);
        // The list stays put while a photo is open, so Next and Previous keep their meaning.
        if self.stale && !self.viewing {
            let wait = Duration::from_millis(1500).saturating_sub(self.loaded.elapsed());
            if wait.is_zero() || self.fetch.is_none() {
                self.reload();
            } else {
                ctx.request_repaint_after(wait);
            }
        }
    }

    fn probe_elsewhere(&mut self, ctx: &Context) {
        const EVERY: Duration = Duration::from_secs(3);
        if self.fetch.is_some() || self.probed.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.probed = Some(Instant::now());
        ctx.request_repaint_after(EVERY);
        let before = self.elsewhere;
        self.elsewhere = match (fetch::running(&self.root), before) {
            (false, _) => Elsewhere::Idle,
            (true, Elsewhere::Pausing) => Elsewhere::Pausing,
            (true, _) => Elsewhere::Running,
        };
        if self.elsewhere != Elsewhere::Idle || before != Elsewhere::Idle {
            self.stale = true;
            self.fill_done = self.db.meta("fill_done").unwrap_or(0) == 1;
        }
    }

    fn handle_keys(&mut self, ctx: &Context) {
        let last = self.shown.len().saturating_sub(1);
        for key in std::mem::take(&mut self.keys) {
            let (columns, page) = (self.columns, self.columns * self.page_rows);
            let target = match key {
                Key::ArrowLeft => self.selected.saturating_sub(1),
                Key::ArrowRight => self.selected + 1,
                Key::ArrowUp if self.selected >= columns => self.selected - columns,
                Key::ArrowDown if self.selected + columns <= last => self.selected + columns,
                Key::PageUp => self.selected.saturating_sub(page),
                Key::PageDown => self.selected + page,
                Key::Home => 0,
                Key::End => last,
                Key::Enter => {
                    self.viewing = self.current().is_some();
                    continue;
                }
                _ => continue,
            };
            self.selected = target.min(last);
            self.scroll_to_selected = true;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.viewing {
                self.close_photo(ctx);
            } else if !self.query.is_empty() {
                self.query.clear();
                self.refilter();
            }
        }
        if !self.viewing && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            ctx.memory_mut(|m| m.request_focus(search_id()));
        }
    }

    fn close_photo(&mut self, ctx: &Context) {
        self.viewing = false;
        self.scroll_to_selected = true;
        self.refilter();
        ctx.memory_mut(|m| m.request_focus(grid_id()));
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("Spotlight Vault").font(semibold(16.0)).color(TEXT));
            ui.add_space(10.0);
            let label = ui.label(RichText::new("Search").color(QUIET));
            let filters = 250.0 + ORDER_WIDTH;
            let search = TextEdit::singleline(&mut self.query)
                .id(search_id())
                .hint_text(RichText::new("places and stories").color(QUIET))
                .margin(Margin::symmetric(10, 7))
                .desired_width((ui.available_width() - filters).max(120.0));
            if ui.add(search).labelled_by(label.id).changed() {
                self.refilter();
                self.scroll_to_selected = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (filter, name) in
                    [(Filter::New, "New"), (Filter::Favorites, "Favorites"), (Filter::All, "All")]
                {
                    if tab(ui, name, self.filter == filter).clicked() {
                        self.filter = filter;
                        self.refilter();
                        self.scroll_to_selected = true;
                    }
                }
                let mut order = self.order;
                egui::ComboBox::from_id_salt("order")
                    .width(ORDER_WIDTH)
                    .selected_text(order_name(order))
                    .show_ui(ui, |ui| {
                        for choice in [Order::Arrival, Order::Newest, Order::Oldest] {
                            ui.selectable_value(&mut order, choice, order_name(choice));
                        }
                    })
                    .response
                    .on_hover_text("Sort photos by when Microsoft uploaded them");
                if order != self.order {
                    self.sort_by(order, ui.ctx());
                }
            });
        });
    }

    fn bottom_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_centered(|ui| {
            let mut count = photos(self.photos.len());
            let full = self.photos.iter().filter(|p| p.file.is_some());
            let (files, bytes) = full.fold((0, 0), |(files, bytes), p| (files + 1, bytes + p.bytes));
            if files > 0 {
                count += &format!(", {files} in 4K ({})", size(bytes));
            }
            ui.label(count);
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match &self.fetch {
                    Some(fetch) => {
                        let stopping = fetch.stop.load(Relaxed);
                        if ui.add_enabled(!stopping, button("Pause")).clicked() {
                            fetch.stop.store(true, Relaxed);
                        }
                    }
                    None if self.elsewhere != Elsewhere::Idle => {
                        let running = self.elsewhere == Elsewhere::Running;
                        if ui.add_enabled(running, button("Pause")).clicked() {
                            match fetch::pause_other(&self.root) {
                                Ok(()) => self.elsewhere = Elsewhere::Pausing,
                                Err(e) => self.say(format!("The fetch was not paused: {e}.")),
                            }
                        }
                    }
                    None => {
                        let name = match (self.fill_done, self.photos.is_empty()) {
                            (true, _) => "Fetch new",
                            (false, true) => "Start first fill",
                            (false, false) => "Continue first fill",
                        };
                        // An open photo has its own main action, so this one steps back.
                        let start = if self.viewing { ui.add(button(name)) } else { primary(ui, name) };
                        if start.clicked() {
                            self.start_fetch(&ctx);
                        }
                    }
                }
                ui.add_space(8.0);
                let mut on = self.daily.unwrap_or(false);
                let toggle = ui
                    .scope(|ui| {
                        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, QUIET);
                        ui.add_enabled(self.daily.is_some(), egui::Checkbox::new(&mut on, "Daily top-up"))
                    })
                    .inner;
                if toggle.on_hover_text("Looks for new photos once a day at noon, or when the PC is next on.").changed() {
                    self.daily = None;
                    self.in_background(&ctx, move |root| {
                        Event::Daily(win::set_daily_task(root, on).map(|()| on))
                    });
                }
                ui.add_space(8.0);
                let status = self.status();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(status).color(QUIET)).truncate());
                });
            });
        });
    }

    fn status(&self) -> String {
        // The answer to a click comes before the progress of a fetch, for a moment.
        if !self.note.is_empty() && self.noted.elapsed() < Duration::from_secs(6) {
            return self.note.clone();
        }
        let Some(fetch) = &self.fetch else {
            return match self.elsewhere {
                Elsewhere::Idle => self.note.clone(),
                Elsewhere::Running => "Fetching in the background. Photos appear here as they arrive.".into(),
                Elsewhere::Pausing => "Pausing after the current check.".into(),
            };
        };
        let p = &fetch.progress;
        if fetch.stop.load(Relaxed) {
            return "Pausing after the current check.".into();
        }
        if p.first_fill {
            format!("First fill: {} added, {} checks done", p.added, p.requests)
        } else {
            format!("Looking for new photos: {} added", p.added)
        }
    }

    fn grid(&mut self, ui: &mut Ui) {
        if self.shown.is_empty() {
            self.grid_active = false;
            self.empty(ui);
            return;
        }
        let width = ui.available_width();
        let height = ui.available_height();
        self.columns = ((width / CELL_WIDTH) as usize).max(2);
        let cell_w = (width - GAP * (self.columns - 1) as f32) / self.columns as f32;
        let step = vec2(cell_w + GAP, cell_w * 9.0 / 16.0 + GAP);
        self.page_rows = ((height / step.y) as usize).max(1);
        let rows = self.shown.len().div_ceil(self.columns);

        ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, view| {
            let total = vec2(width, rows as f32 * step.y - GAP);
            let (_, area) = ui.allocate_space(total);
            // The grid is one Tab stop and the arrow keys move inside it.
            let grid = ui.interact(area, grid_id(), Sense::click());
            let cell = |i: usize| {
                let at = vec2((i % self.columns) as f32 * step.x, (i / self.columns) as f32 * step.y);
                Rect::from_min_size(area.min + at, step - Vec2::splat(GAP))
            };
            let at_pointer = |p: Pos2| {
                let offset = p - area.min;
                let column = ((offset.x / step.x) as usize).min(self.columns - 1);
                let i = (offset.y / step.y) as usize * self.columns + column;
                (i < self.shown.len()).then_some(i)
            };
            let hovered = grid.hover_pos().and_then(at_pointer);
            let focused = ui.memory(|m| m.focused());
            self.grid_active = focused.is_none() || focused == Some(grid_id());

            let first = (view.min.y / step.y) as usize * self.columns;
            let end = ((view.max.y / step.y) as usize + 1) * self.columns;
            let mut wanted = Vec::new();
            for i in (first..end.min(self.shown.len())).rev() {
                let photo = &self.photos[self.shown[i]];
                let rect = cell(i);
                let painter = ui.painter_at(rect);
                wanted.push(thumb_request(&self.root, photo));
                match self.thumbs.get(&photo.id) {
                    Some(Slot::Ready(texture)) => {
                        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                        painter.image(texture.id(), rect, uv, Color32::WHITE);
                    }
                    Some(Slot::Failed(_)) => {
                        painter.rect_filled(rect, 0, FIELD);
                        painter.text(rect.center(), Align2::CENTER_CENTER, "No preview", FontId::proportional(14.0), QUIET);
                    }
                    None => {
                        painter.rect_filled(rect, 0, PANEL);
                    }
                }
                if photo.favorite {
                    let spot = rect.right_top() + vec2(-18.0, 18.0);
                    painter.circle_filled(spot, 12.0, WALL);
                    painter.text(spot, Align2::CENTER_CENTER, "♥", FontId::proportional(15.0), AMBER);
                }
                let selected = i == self.selected;
                if hovered == Some(i) || (selected && self.grid_active) {
                    let strip = Rect::from_min_max(rect.left_bottom() - vec2(0.0, 30.0), rect.max);
                    painter.rect_filled(strip, 0, Color32::from_rgba_unmultiplied(10, 10, 10, 225));
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        photo.place.clone(),
                        FontId::proportional(14.0),
                        TEXT,
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(strip.width() - 20.0);
                    let text = painter.layout_job(job);
                    painter.galley(strip.left_center() + vec2(10.0, -text.size().y / 2.0), text, TEXT);
                }
                if selected {
                    let stroke = if self.grid_active { Stroke::new(3.0, AMBER) } else { Stroke::new(1.0, QUIET) };
                    painter.rect_stroke(rect, 0, stroke, StrokeKind::Inside);
                }
            }
            self.thumbs.want(wanted);

            if std::mem::take(&mut self.scroll_to_selected) {
                ui.scroll_to_rect(cell(self.selected), None);
            }
            if grid.clicked() {
                let by_mouse = ui.input(|i| i.pointer.any_click());
                if let Some(i) = if by_mouse { hovered } else { Some(self.selected) } {
                    self.selected = i;
                    self.viewing = true;
                }
            }
            let label = format!(
                "Photo grid, {} of {} selected: {}",
                self.selected + 1,
                self.shown.len(),
                self.current().map_or("", |p| &p.place)
            );
            grid.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            if hovered.is_some() {
                grid.on_hover_cursor(CursorIcon::PointingHand);
            }
        });
    }

    fn empty(&mut self, ui: &mut Ui) {
        if self.photos.is_empty() {
            if self.fetch.is_some() || self.elsewhere != Elsewhere::Idle {
                message(ui, "Looking for the first photos", "They appear here as soon as they are found.");
            } else {
                message(
                    ui,
                    "The vault is empty",
                    "The first fill makes a list of Spotlight photos. Each one is downloaded when you scroll to it, and saved in 4K when you set it as your wallpaper. Choose Start first fill below.",
                );
            }
        } else if !self.query.trim().is_empty() {
            let title = format!("Nothing matches \"{}\"", self.query.trim());
            if message_with(ui, &title, "Search looks at place names, titles and stories.", "Clear search") {
                self.query.clear();
                self.refilter();
            }
        } else {
            let (title, body) = match self.filter {
                Filter::Favorites => ("No favorites yet", "Open a photo and choose Add to favorites."),
                _ => (
                    "Nothing new in the last 14 days",
                    "Photos found after the first fill show up here. Photos from the first fill are under All.",
                ),
            };
            if message_with(ui, title, body, "Show all photos") {
                self.filter = Filter::All;
                self.refilter();
            }
        }
    }

    fn photo_info(&mut self, ui: &mut Ui) {
        let Some(photo) = self.current().cloned() else { return };
        let ctx = ui.ctx().clone();
        let saving = self.saving.contains(&photo.id);

        ui.horizontal(|ui| {
            if ui.add(button("Back to grid")).clicked() {
                self.close_photo(&ctx);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{} of {}", self.selected + 1, self.shown.len())).color(QUIET));
            });
        });
        ui.add_space(22.0);
        ui.label(RichText::new(&photo.place).font(semibold(23.0)).color(TEXT));
        ui.add_space(18.0);

        let wallpaper = if saving && photo.file.is_none() { "Downloading in 4K" } else { "Set as wallpaper" };
        if ui.add_enabled_ui(!saving, |ui| primary_wide(ui, wallpaper)).inner.clicked() {
            self.save_full(photo.clone(), true, &ctx);
        }
        ui.add_space(4.0);
        let favorite = if photo.favorite { "Remove from favorites" } else { "Add to favorites" };
        if ui.add_sized([ui.available_width(), 34.0], button(favorite)).clicked() {
            match self.db.set_favorite(&photo.id, !photo.favorite) {
                Ok(()) => {
                    let i = self.shown[self.selected];
                    self.photos[i].favorite = !photo.favorite;
                }
                Err(e) => self.say(format!("The favorite was not saved: {e}.")),
            }
        }
        ui.add_space(4.0);
        let full = vec2(ui.available_width(), 34.0);
        if let Some(file) = &photo.file {
            if ui.add_sized(full, button("Show in folder")).clicked()
                && let Err(e) = win::show_in_folder(&fetch::images_dir(&self.root).join(file))
            {
                self.say(format!("The folder did not open: {e}."));
            }
        } else if ui.add_enabled_ui(!saving, |ui| ui.add_sized(full, button("Save in 4K"))).inner.clicked() {
            self.save_full(photo.clone(), false, &ctx);
        }
        ui.add_space(22.0);

        Panel::bottom("steps").frame(Frame::new().inner_margin(Margin { top: 14, ..Default::default() })).show_separator_line(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                let half = vec2((ui.available_width() - ui.spacing().item_spacing.x) / 2.0, 34.0);
                if ui.add_enabled(self.selected > 0, button("Previous").min_size(half)).clicked() {
                    self.selected -= 1;
                }
                if ui.add_enabled(self.selected + 1 < self.shown.len(), button("Next").min_size(half)).clicked() {
                    self.selected += 1;
                }
            });
        });
        ScrollArea::vertical().id_salt(&photo.id).auto_shrink(false).show(ui, |ui| {
            ui.label(RichText::new(&photo.title).font(semibold(16.0)).color(TEXT));
            ui.add_space(6.0);
            ui.label(RichText::new(&photo.story).size(15.0).color(TEXT).line_height(Some(22.0)));
            ui.add_space(14.0);
            ui.label(RichText::new(&photo.credit).size(13.0).color(QUIET));
            if let Some(date) = photo.uploaded.as_deref().and_then(api::readable_date) {
                ui.label(RichText::new(format!("Uploaded by Microsoft on {date}")).size(13.0).color(QUIET));
            }
        });
    }

    /// Puts the 4K file in the vault if it is not there yet, and then makes it the wallpaper if asked to.
    fn save_full(&mut self, photo: Photo, wallpaper: bool, ctx: &Context) {
        self.saving.insert(photo.id.clone());
        let turns = self.wallpaper_turn.clone();
        let turn = if wallpaper { turns.fetch_add(1, Relaxed) + 1 } else { 0 };
        self.in_background(ctx, move |root| {
            let images = fetch::images_dir(root);
            let saved = match photo.file.filter(|file| images.join(file).is_file()) {
                Some(file) => Ok((file, photo.bytes)),
                None => fetch::save_full(root, &photo.id, &photo.place, &photo.image_url),
            };
            let note = match &saved {
                Ok((file, _)) if !wallpaper => format!("Saved as images\\{file}."),
                // Another photo was chosen while this one was downloading.
                Ok(_) if turns.load(Relaxed) != turn => String::new(),
                Ok((file, _)) => match win::set_wallpaper(&images.join(file)) {
                    Ok(()) => format!("Wallpaper set: {}.", photo.place),
                    Err(e) => format!("The wallpaper was not changed: {e}."),
                },
                Err(e) if wallpaper => format!("The wallpaper was not changed: {e}."),
                Err(e) => format!("The photo was not saved: {e}."),
            };
            Event::Saved { id: photo.id, saved: saved.ok(), note }
        });
    }

    fn photo_view(&mut self, ui: &mut Ui) {
        let Some(photo) = self.current().cloned() else { return };
        let next = self.shown.get(self.selected + 1).map(|&i| self.photos[i].clone());
        let area = ui.max_rect();
        let photo_rect = fit(area, 16.0 / 9.0);

        // Only `thumbs` downloads previews, so a photo opened before its tile was ready is not downloaded twice.
        let both = || next.iter().chain([&photo]);
        self.thumbs.want(both().map(|p| thumb_request(&self.root, p)).collect());
        let screen = ui.input(|i| i.viewport().monitor_size).unwrap_or(vec2(1920.0, 1080.0)) * ui.pixels_per_point();
        let wanted = both().filter_map(|p| {
            let path = match &p.file {
                Some(file) => fetch::images_dir(&self.root).join(file),
                None if matches!(self.thumbs.get(&p.id), Some(Slot::Ready(_))) => fetch::thumb_path(&self.root, &p.id),
                None => return None,
            };
            Some(Request { key: key(&path), path, source: None, url: None, fit: [screen.x as u32, screen.y as u32] })
        });
        self.large.want(wanted.collect());

        // Whatever is ready stands in, stretched, until something sharper is.
        let full = photo.file.as_ref().map(|file| key(&fetch::images_dir(&self.root).join(file)));
        let preview = key(&fetch::thumb_path(&self.root, &photo.id));
        let mut best = None;
        let mut damaged = false;
        for name in full.iter().chain([&preview]) {
            match self.large.get(name) {
                Some(Slot::Ready(texture)) if best.is_none() => best = Some(texture.id()),
                Some(Slot::Failed(_)) => damaged |= full.as_ref() == Some(name),
                _ => {}
            }
        }
        let mut no_preview = false;
        match self.thumbs.get(&photo.id) {
            Some(Slot::Ready(texture)) if best.is_none() => best = Some(texture.id()),
            Some(Slot::Failed(_)) => no_preview = true,
            _ => {}
        }

        if damaged {
            if self.saving.contains(&photo.id) {
                message(ui, "Downloading this photo again", "It appears here as soon as it is saved.");
                return;
            }
            let body = format!("images\\{} is missing or damaged.", photo.file.as_deref().unwrap_or_default());
            if message_with(ui, "This photo cannot be shown", &body, "Download again") {
                self.save_full(Photo { file: None, ..photo }, false, ui.ctx());
            }
        } else if let Some(texture) = best {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().image(texture, photo_rect, uv, Color32::WHITE);
        } else if no_preview {
            message(
                ui,
                "This photo could not be downloaded",
                "Check your internet connection. The app tries again every 30 seconds while the photo is open.",
            );
        } else {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, "Loading photo", FontId::proportional(15.0), QUIET);
        }
    }
}

impl eframe::App for App {
    /// Takes the navigation keys before egui uses the arrows to move focus between buttons.
    fn raw_input_hook(&mut self, _: &Context, input: &mut egui::RawInput) {
        let (viewing, grid) = (self.viewing, self.grid_active && !self.viewing);
        let keys = &mut self.keys;
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed, modifiers, .. } = event else { return true };
            let ours = match key {
                Key::ArrowLeft | Key::ArrowRight => viewing || grid,
                Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown | Key::Home | Key::End | Key::Enter => grid,
                _ => false,
            };
            if !ours || modifiers.any() {
                return true;
            }
            if *pressed {
                keys.push(*key);
            }
            false
        });
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.thumbs.begin_frame(&ctx);
        self.large.begin_frame(&ctx);
        self.handle_events(&ctx);
        self.handle_keys(&ctx);

        let bar = Frame::new().fill(PANEL).inner_margin(Margin::symmetric(16, 0));
        Panel::bottom("status").exact_size(52.0).frame(bar).show_separator_line(false).show(ui, |ui| self.bottom_bar(ui));
        if self.viewing {
            let side = Frame::new().fill(PANEL).inner_margin(Margin::same(18));
            Panel::right("info")
                .exact_size(INFO_WIDTH)
                .resizable(false)
                .frame(side)
                .show_separator_line(false)
                .show(ui, |ui| self.photo_info(ui));
            CentralPanel::no_frame().frame(Frame::new().fill(WALL)).show(ui, |ui| self.photo_view(ui));
        } else {
            Panel::top("search").exact_size(56.0).frame(bar).show_separator_line(false).show(ui, |ui| self.top_bar(ui));
            CentralPanel::no_frame().frame(Frame::new().fill(WALL)).show(ui, |ui| self.grid(ui));
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if let Some(fetch) = &self.fetch {
            fetch.stop.store(true, Relaxed);
        }
    }
}

fn search_id() -> egui::Id {
    egui::Id::unique("search field")
}

fn grid_id() -> egui::Id {
    egui::Id::unique("photo grid")
}

fn key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn thumb_request(root: &Path, photo: &Photo) -> Request {
    Request {
        key: photo.id.clone(),
        path: fetch::thumb_path(root, &photo.id),
        source: photo.file.as_ref().map(|file| fetch::images_dir(root).join(file)),
        url: Some(photo.image_url.clone()),
        fit: [480, 270],
    }
}

fn fit(area: Rect, aspect: f32) -> Rect {
    let width = area.width().min(area.height() * aspect);
    Rect::from_center_size(area.center(), vec2(width, width / aspect))
}

fn order_name(order: Order) -> &'static str {
    match order {
        Order::Arrival => "Default order",
        Order::Newest => "Newest first",
        Order::Oldest => "Oldest first",
    }
}

fn photos(n: usize) -> String {
    if n == 1 { "1 photo".into() } else { format!("{n} photos") }
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 { format!("{:.1} GB", mb / 1000.0) } else { format!("{mb:.0} MB") }
}

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

fn button(label: &str) -> Button<'static> {
    Button::new(label.to_string()).min_size(vec2(0.0, 34.0))
}

fn primary(ui: &mut Ui, label: &str) -> Response {
    primary_sized(ui, label, 0.0)
}

fn primary_wide(ui: &mut Ui, label: &str) -> Response {
    let width = ui.available_width();
    primary_sized(ui, label, width)
}

fn primary_sized(ui: &mut Ui, label: &str, width: f32) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, fill) in
            [(&mut w.inactive, AMBER), (&mut w.hovered, AMBER_HOVER), (&mut w.active, AMBER_PRESSED)]
        {
            state.weak_bg_fill = fill;
            state.fg_stroke.color = INK;
        }
        w.active.bg_stroke = Stroke::new(2.0, Color32::WHITE);
        ui.add_sized([width, 34.0], Button::new(RichText::new(label).font(semibold(15.0))))
    })
    .inner
}

fn tab(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let text = RichText::new(label).color(if selected { AMBER } else { TEXT });
    let response = ui.add(Button::new(text).frame_when_inactive(false).min_size(vec2(0.0, 34.0)));
    if selected {
        let r = response.rect;
        ui.painter().hline(r.left() + 8.0..=r.right() - 8.0, r.bottom() - 4.0, Stroke::new(2.0, AMBER));
    }
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, label));
    response
}

fn message(ui: &mut Ui, title: &str, body: &str) {
    message_box(ui, title, body, None);
}

fn message_with(ui: &mut Ui, title: &str, body: &str, action: &str) -> bool {
    message_box(ui, title, body, Some(action))
}

fn message_box(ui: &mut Ui, title: &str, body: &str, action: Option<&str>) -> bool {
    let area = ui.max_rect();
    let rect = Rect::from_center_size(area.center(), vec2(area.width().min(440.0), 190.0));
    let mut clicked = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.label(RichText::new(title).font(semibold(21.0)).color(TEXT));
        ui.add_space(6.0);
        ui.label(RichText::new(body).size(15.0).color(QUIET).line_height(Some(22.0)));
        if let Some(action) = action {
            ui.add_space(14.0);
            clicked = ui.add(button(action)).clicked();
        }
    });
    clicked
}

pub fn style(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let folder = PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts");
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut semibold = fallback.clone();
    // Segoe UI is already on every Windows PC, so the app matches its surroundings without bundling a font.
    for (file, name) in [("segoeui.ttf", "segoe"), ("seguisb.ttf", "segoe semibold")] {
        if let Ok(bytes) = std::fs::read(folder.join(file)) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
            match name {
                "segoe" => fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, name.into()),
                _ => semibold.insert(0, name.into()),
            }
        }
    }
    fonts.families.insert(FontFamily::Name("semibold".into()), semibold);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        for (kind, size) in [(TextStyle::Body, 14.5), (TextStyle::Button, 14.5), (TextStyle::Small, 13.0)] {
            style.text_styles.insert(kind, FontId::proportional(size));
        }
        style.spacing.item_spacing = vec2(8.0, 4.0);
        style.spacing.button_padding = vec2(14.0, 7.0);
        style.spacing.icon_width = 18.0;
        let v = &mut style.visuals;
        v.interact_cursor = Some(CursorIcon::PointingHand);
        v.panel_fill = WALL;
        v.extreme_bg_color = FIELD;
        v.text_edit_bg_color = Some(FIELD);
        v.selection.bg_fill = Color32::from_rgb(110, 72, 14);
        v.selection.stroke = Stroke::new(2.0, AMBER);
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = TEXT;
        for state in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            state.corner_radius = CornerRadius::same(3);
            state.expansion = 0.0;
            state.fg_stroke = Stroke::new(1.5, TEXT);
            state.bg_stroke = Stroke::NONE;
            state.bg_fill = FIELD;
            state.weak_bg_fill = FIELD;
        }
        w.hovered.weak_bg_fill = FIELD_HOVER;
        w.hovered.bg_fill = FIELD_HOVER;
        // egui also draws the keyboard focus with the active style.
        w.active.weak_bg_fill = FIELD_HOVER;
        w.active.bg_fill = FIELD_HOVER;
        w.active.bg_stroke = Stroke::new(2.0, AMBER);
    });
}
