//! GTK4 / libadwaita user interface.

pub mod add_dialog;
pub mod card;
pub mod chart;
pub mod history;
pub mod mini;
pub mod prefs;
pub mod tray;
pub mod window;

use crate::config::{Layout, Settings, Theme};
use crate::ipc::{IpcRequest, IpcResponse};
use crate::model::*;
use crate::queue::{Command, DuplicateDecision, DuplicateKind, Event, QueueHandle};
use adw::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub const APP_ID: &str = "io.github.flowtransfer.FlowTransfer";

pub struct App {
    pub gtk_app: adw::Application,
    pub queue: QueueHandle,
    pub settings: RefCell<Settings>,
    pub jobs: RefCell<HashMap<JobId, Job>>,
    pub window: RefCell<Option<Rc<window::MainWindow>>>,
    pub mini: RefCell<Option<mini::MiniWindow>>,
    pub tray: RefCell<Option<tray::TrayHandle>>,
    pub last_speed: Cell<f64>,
    pub quitting: Cell<bool>,
}

pub fn apply_theme(theme: Theme) {
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match theme {
        Theme::System => adw::ColorScheme::Default,
        Theme::Light => adw::ColorScheme::ForceLight,
        Theme::Dark => adw::ColorScheme::ForceDark,
    });
}

pub fn open_folder(path: &std::path::Path) {
    let dir = if path.is_dir() { path.to_path_buf() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
    let file = gio::File::for_path(&dir);
    let launcher = gtk::FileLauncher::new(Some(&file));
    launcher.launch(None::<&gtk::Window>, gio::Cancellable::NONE, |_| {});
}

/// Entry point: builds the adw::Application and runs the main loop.
pub fn run(settings: Settings, queue: QueueHandle, events: async_channel::Receiver<Event>, ipc_rx: Option<async_channel::Receiver<(IpcRequest, std::sync::mpsc::Sender<IpcResponse>)>>, args: Vec<String>) -> i32 {
    let gtk_app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    let app = Rc::new(App {
        gtk_app: gtk_app.clone(),
        queue,
        settings: RefCell::new(settings),
        jobs: RefCell::new(HashMap::new()),
        window: RefCell::new(None),
        mini: RefCell::new(None),
        tray: RefCell::new(None),
        last_speed: Cell::new(0.0),
        quitting: Cell::new(false),
    });

    let events = RefCell::new(Some(events));
    let ipc_rx = RefCell::new(ipc_rx);
    {
        let app = app.clone();
        gtk_app.connect_startup(move |_| {
            load_css();
            apply_theme(app.settings.borrow().theme);
            app.install_actions();
            if let Some(ev) = events.borrow_mut().take() {
                let a = app.clone();
                glib::spawn_future_local(async move {
                    while let Ok(e) = ev.recv().await {
                        a.handle_event(e);
                    }
                });
            }
            if let Some(rx) = ipc_rx.borrow_mut().take() {
                let a = app.clone();
                glib::spawn_future_local(async move {
                    while let Ok((req, reply)) = rx.recv().await {
                        let resp = a.handle_ipc(req);
                        let _ = reply.send(resp);
                    }
                });
            }
            app.start_tray();
        });
    }
    {
        let app = app.clone();
        gtk_app.connect_activate(move |_| app.show_main());
    }
    {
        let app = app.clone();
        gtk_app.connect_open(move |_, files, _| {
            app.ensure_window();
            for f in files {
                let uri = f.uri().to_string();
                let arg = if uri.starts_with("file://") { f.path().map(|p| p.to_string_lossy().to_string()).unwrap_or(uri) } else { uri };
                if let Some(req) = crate::ipc::request_from_arg(&arg) {
                    app.handle_ipc(req);
                }
            }
            app.show_main();
        });
    }
    {
        let app = app.clone();
        gtk_app.connect_shutdown(move |_| {
            app.queue.send(Command::Flush);
            app.queue.send(Command::Shutdown);
            if let Some(t) = app.tray.borrow().as_ref() {
                t.shutdown();
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        });
    }
    let code = gtk_app.run_with_args(&args);
    code.value()
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("../../data/style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

impl App {
    fn ensure_window(self: &Rc<Self>) -> Rc<window::MainWindow> {
        if let Some(w) = self.window.borrow().as_ref() {
            return w.clone();
        }
        let w = window::MainWindow::new(self.clone());
        *self.window.borrow_mut() = Some(w.clone());
        // Replay known jobs into the fresh window.
        let jobs: Vec<Job> = self.jobs.borrow().values().cloned().collect();
        for j in jobs {
            w.add_card(&j, false);
        }
        w
    }

    pub fn show_main(self: &Rc<Self>) {
        let w = self.ensure_window();
        if let Some(m) = self.mini.borrow().as_ref() {
            m.window.set_visible(false);
        }
        w.window.present();
    }

    pub fn show_queue(self: &Rc<Self>) {
        let w = self.ensure_window();
        w.show_page("queue");
        w.window.present();
    }

    pub fn toggle_mini(self: &Rc<Self>) {
        let showing_mini = self.mini.borrow().as_ref().map(|m| m.window.is_visible()).unwrap_or(false);
        if showing_mini {
            self.show_main();
        } else {
            if self.mini.borrow().is_none() {
                *self.mini.borrow_mut() = Some(mini::MiniWindow::new(self.clone()));
            }
            if let Some(w) = self.window.borrow().as_ref() {
                w.window.set_visible(false);
            }
            if let Some(m) = self.mini.borrow().as_ref() {
                m.window.present();
            }
        }
    }

    pub fn toast(&self, msg: &str) {
        if let Some(w) = self.window.borrow().as_ref() {
            w.toast(msg);
        }
    }

    pub fn set_layout(self: &Rc<Self>, layout: Layout) {
        if let Some(w) = self.window.borrow().as_ref() {
            w.rebuild(layout);
        }
    }

    fn start_tray(self: &Rc<Self>) {
        if !self.settings.borrow().show_tray_icon {
            return;
        }
        let (tx, rx) = async_channel::unbounded();
        *self.tray.borrow_mut() = tray::start(tx);
        if self.tray.borrow().is_some() {
            // Keep running in the background while the tray exists.
            self.gtk_app.hold();
        }
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    tray::TrayMsg::ToggleWindow => {
                        let visible = app.window.borrow().as_ref().map(|w| w.window.is_visible() && w.window.is_active()).unwrap_or(false);
                        if visible {
                            if let Some(w) = app.window.borrow().as_ref() {
                                w.window.set_visible(false);
                            }
                        } else {
                            app.show_main();
                        }
                    }
                    tray::TrayMsg::ShowWindow => app.show_main(),
                    tray::TrayMsg::AddDownload => {
                        app.show_main();
                        add_dialog::show(app.clone(), None);
                    }
                    tray::TrayMsg::PauseAll => app.queue.send(Command::PauseAll),
                    tray::TrayMsg::ResumeAll => app.queue.send(Command::ResumeAll),
                    tray::TrayMsg::Quit => app.quit(),
                }
            }
        });
    }

    pub fn quit(self: &Rc<Self>) {
        self.quitting.set(true);
        self.gtk_app.quit();
    }

    /// Whether closing the main window should hide instead of quit.
    pub fn hide_on_close(&self) -> bool {
        self.tray.borrow().is_some() && !self.quitting.get()
    }

    // ----- actions & shortcuts ------------------------------------------------

    fn install_actions(self: &Rc<Self>) {
        let a = &self.gtk_app;
        let add = |name: &str, accels: &[&str], f: Box<dyn Fn(&Rc<App>)>| {
            let action = gio::SimpleAction::new(name, None);
            let app = self.clone();
            action.connect_activate(move |_, _| f(&app));
            a.add_action(&action);
            if !accels.is_empty() {
                a.set_accels_for_action(&format!("app.{name}"), accels);
            }
        };
        add("add", &["<Control>n"], Box::new(|app| { app.show_main(); add_dialog::show(app.clone(), None); }));
        add("paste", &["<Control><Shift>v"], Box::new(|app| app.paste_from_clipboard(true)));
        add("preferences", &["<Control>comma"], Box::new(|app| { app.show_main(); prefs::show(app.clone()); }));
        add("mini", &["<Control>m"], Box::new(|app| app.toggle_mini()));
        add("quit", &["<Control>q"], Box::new(|app| app.quit()));
        add("pause-all", &["<Control><Shift>p"], Box::new(|app| app.queue.send(Command::PauseAll)));
        add("resume-all", &["<Control><Shift>r"], Box::new(|app| app.queue.send(Command::ResumeAll)));
        add("search", &["<Control>f"], Box::new(|app| if let Some(w) = app.window.borrow().as_ref() { w.focus_search(); }));
        add("toggle-layout", &["<Control>l"], Box::new(|app| {
            let l = { let mut s = app.settings.borrow_mut(); s.layout = if s.layout == Layout::Cards { Layout::Compact } else { Layout::Cards }; let _ = s.save(); s.layout };
            app.set_layout(l);
        }));
        add("clear-finished", &["<Control><Shift>Delete"], Box::new(|app| {
            let ids: Vec<JobId> = app.jobs.borrow().values().filter(|j| j.state.is_terminal()).map(|j| j.id).collect();
            for id in ids { app.queue.send(Command::Remove { id, delete_file: false }); }
        }));
        add("shortcuts", &["<Control>question"], Box::new(|app| app.show_shortcuts()));
        add("about", &[], Box::new(|app| app.show_about()));
        add("history", &["<Control>h"], Box::new(|app| if let Some(w) = app.window.borrow().as_ref() { w.show_page("history"); }));
    }

    pub fn paste_from_clipboard(self: &Rc<Self>, interactive: bool) {
        let Some(w) = self.window.borrow().as_ref().map(|w| w.window.clone()) else { return };
        let app = self.clone();
        w.clipboard().read_text_async(gio::Cancellable::NONE, move |res| {
            if let Ok(Some(text)) = res {
                let urls: Vec<String> = text.split_whitespace().filter(|s| crate::util::looks_like_url(s)).map(|s| s.to_string()).collect();
                if urls.is_empty() {
                    if interactive {
                        app.toast("Clipboard does not contain a URL");
                    }
                    return;
                }
                let req = IpcRequest { action: "add".into(), url: Some(urls.join(" ")), interactive: true, ..Default::default() };
                if interactive {
                    add_dialog::show(app.clone(), Some(req));
                } else if let Some(w) = app.window.borrow().as_ref() {
                    w.offer_clipboard_url(urls[0].clone());
                }
            }
        });
    }

    fn show_shortcuts(self: &Rc<Self>) {
        let Some(w) = self.window.borrow().as_ref().map(|w| w.window.clone()) else { return };
        let d = adw::Dialog::builder().title("Keyboard shortcuts").content_width(420).build();
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());
        let g = adw::PreferencesGroup::new();
        g.set_margin_top(12);
        g.set_margin_bottom(18);
        g.set_margin_start(16);
        g.set_margin_end(16);
        for (k, v) in [
            ("Ctrl+N", "Add download"), ("Ctrl+Shift+V", "Add from clipboard"), ("Ctrl+F", "Search queue"),
            ("Ctrl+H", "History"), ("Ctrl+L", "Toggle cards / compact"), ("Ctrl+M", "Mini mode"),
            ("Ctrl+Shift+P", "Pause all"), ("Ctrl+Shift+R", "Resume all"), ("Ctrl+Shift+Del", "Clear finished"),
            ("Ctrl+,", "Preferences"), ("Ctrl+Q", "Quit"),
        ] {
            let row = adw::ActionRow::builder().title(v).build();
            let l = gtk::Label::new(Some(k));
            l.add_css_class("ft-kbd");
            l.set_valign(gtk::Align::Center);
            row.add_suffix(&l);
            g.add(&row);
        }
        tv.set_content(Some(&g));
        d.set_child(Some(&tv));
        d.present(Some(&w));
    }

    fn show_about(self: &Rc<Self>) {
        let Some(w) = self.window.borrow().as_ref().map(|w| w.window.clone()) else { return };
        let about = adw::AboutDialog::builder()
            .application_name("FlowTransfer")
            .application_icon(APP_ID)
            .developer_name("FlowTransfer contributors")
            .version(env!("CARGO_PKG_VERSION"))
            .website("https://github.com/flowtransfer/flowtransfer")
            .issue_url("https://github.com/flowtransfer/flowtransfer/issues")
            .license_type(gtk::License::Gpl30)
            .comments("High-performance download and transfer manager for Linux.\nMedia support powered by yt-dlp and ffmpeg.")
            .build();
        about.present(Some(&w));
    }

    // ----- IPC ---------------------------------------------------------------------

    pub fn handle_ipc(self: &Rc<Self>, req: IpcRequest) -> IpcResponse {
        match req.action.as_str() {
            "ping" => IpcResponse { ok: true, version: Some(env!("CARGO_PKG_VERSION").into()), ..Default::default() },
            "show" => { self.show_main(); IpcResponse { ok: true, ..Default::default() } }
            "pause-all" => { self.queue.send(Command::PauseAll); IpcResponse { ok: true, ..Default::default() } }
            "resume-all" => { self.queue.send(Command::ResumeAll); IpcResponse { ok: true, ..Default::default() } }
            "add" => {
                let url = req.url.clone().filter(|u| !u.trim().is_empty());

                // A desktop action can request an empty interactive Add dialog.
                // In that case there is intentionally no URL yet; the user will
                // enter it in the dialog.
                if req.interactive && url.is_none() {
                    self.show_main();
                    add_dialog::show(self.clone(), Some(req));
                    return IpcResponse { ok: true, ..Default::default() };
                }

                let Some(url) = url else {
                    return IpcResponse { ok: false, error: Some("missing url".into()), ..Default::default() };
                };
                if req.interactive {
                    self.show_main();
                    add_dialog::show(self.clone(), Some(req));
                    return IpcResponse { ok: true, ..Default::default() };
                }
                let s = self.settings.borrow().clone();
                let kind = match req.mode.as_deref() {
                    Some("http") => JobKind::Http,
                    Some("media") => JobKind::Media,
                    Some("local") => JobKind::LocalTransfer,
                    _ => if crate::engine::local::is_local_source(&url) { JobKind::LocalTransfer } else if crate::util::is_probably_media_url(&url) { JobKind::Media } else { JobKind::Http },
                };
                let dir = req.dir.as_ref().map(std::path::PathBuf::from).unwrap_or(if kind == JobKind::Media { s.media_dir.clone() } else { s.download_dir.clone() });
                let mut job = Job::new(kind, url, dir);
                job.filename = req.filename.as_ref().map(|f| crate::util::sanitize_filename(f));
                job.segments = s.default_segments;
                job.max_retries = s.max_retries;
                job.proxy = req.proxy.clone();
                job.checksum = req.checksum.as_deref().and_then(crate::checksum::parse_user_checksum);
                let mut auth = Auth { referrer: req.referrer.clone(), ..Default::default() };
                if let Some(c) = &req.cookies { auth.headers.push(("Cookie".into(), c.clone())); }
                if let Some(ua) = &req.user_agent { auth.headers.push(("User-Agent".into(), ua.clone())); }
                for (k, v) in &req.headers { auth.headers.push((k.clone(), v.clone())); }
                if auth.referrer.is_some() || !auth.headers.is_empty() { job.auth = Some(auth); }
                if kind == JobKind::Media {
                    job.media = Some(MediaOptions { format: s.media.format.clone(), output_template: s.media.output_template.clone(), ..Default::default() });
                }
                let id = job.id;
                self.queue.send(Command::Add(job));
                self.toast("Download added");
                IpcResponse { ok: true, id: Some(id.to_string()), ..Default::default() }
            }
            other => IpcResponse { ok: false, error: Some(format!("unknown action {other}")), ..Default::default() },
        }
    }

    // ----- queue events --------------------------------------------------------------

    fn handle_event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Ready(jobs) => {
                let mut map = self.jobs.borrow_mut();
                for j in jobs {
                    map.insert(j.id, j);
                }
                drop(map);
                if let Some(w) = self.window.borrow().as_ref() {
                    w.rebuild(self.settings.borrow().layout);
                }
            }
            Event::JobAdded(j) => {
                self.jobs.borrow_mut().insert(j.id, j.clone());
                if let Some(w) = self.window.borrow().as_ref() {
                    w.add_card(&j, true);
                }
            }
            Event::JobUpdated(j) => {
                self.jobs.borrow_mut().insert(j.id, j.clone());
                if let Some(w) = self.window.borrow().as_ref() {
                    w.update_card(&j);
                }
            }
            Event::JobRemoved(id) => {
                self.jobs.borrow_mut().remove(&id);
                if let Some(w) = self.window.borrow().as_ref() {
                    w.remove_card(id);
                }
            }
            Event::Progress(id, p) => {
                if let Some(w) = self.window.borrow().as_ref() {
                    if let Some(j) = self.jobs.borrow().get(&id) {
                        w.progress(j, &p);
                    }
                }
            }
            Event::Log(id, line) => {
                if let Some(w) = self.window.borrow().as_ref() {
                    w.append_log(id, &line);
                }
            }
            Event::GlobalSpeed { speed, active, queued } => {
                self.last_speed.set(speed);
                let (done, total) = self.jobs.borrow().values().filter(|j| j.state.is_active() || j.state == JobState::Queued).fold((0u64, 0u64), |acc, j| (acc.0 + j.downloaded, acc.1 + j.total_size.unwrap_or(0)));
                let fraction = (total > 0).then(|| done as f64 / total as f64);
                if let Some(w) = self.window.borrow().as_ref() {
                    w.set_global_speed(speed, active, queued);
                }
                if let Some(m) = self.mini.borrow().as_ref() {
                    m.update(speed, active, queued, fraction);
                }
                if let Some(t) = self.tray.borrow().as_ref() {
                    t.set_status(if active == 0 && queued == 0 { "Idle".into() } else { format!("{} · {active} active · {queued} queued", crate::util::format_speed(speed)) });
                }
            }
            Event::DuplicateDetected { job, kind } => self.ask_duplicate(job, kind),
            Event::QueueCompleted { completed, failed } => {
                self.toast(&format!("Queue finished: {completed} completed, {failed} failed"));
                if self.settings.borrow().shutdown.enabled {
                    self.shutdown_countdown();
                }
            }
            Event::Notify { title, body } => {
                if self.settings.borrow().notify_on_complete {
                    let n = gio::Notification::new(&title);
                    n.set_body(Some(&body));
                    n.set_icon(&gio::ThemedIcon::new(APP_ID));
                    self.gtk_app.send_notification(None, &n);
                }
            }
            Event::Error(e) => self.toast(&e),
        }
    }

    fn ask_duplicate(self: &Rc<Self>, job: Job, kind: DuplicateKind) {
        let w = self.ensure_window();
        let (heading, body) = match &kind {
            DuplicateKind::InQueue(_) => ("Already in queue", format!("“{}” is already queued. Add it again?", job.display_name())),
            DuplicateKind::InHistory(h) => ("Downloaded before", format!("“{}” was completed on {}. Download again?", job.display_name(), h.finished_at.with_timezone(&chrono::Local).format("%b %d, %H:%M"))),
            DuplicateKind::FileExists(p) => ("File already exists", format!("{} already exists. Replace it or keep both?", p.display())),
        };
        let d = adw::AlertDialog::builder().heading(heading).body(body).build();
        d.add_response("skip", "Skip");
        d.add_response("both", "Keep both");
        d.add_response("replace", "Replace");
        d.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        d.set_response_appearance("both", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("both"));
        d.set_close_response("skip");
        let q = self.queue.clone();
        let id = job.id;
        d.connect_response(None, move |_, r| {
            let decision = match r {
                "replace" => DuplicateDecision::Replace,
                "both" => DuplicateDecision::KeepBoth,
                _ => DuplicateDecision::Skip,
            };
            q.send(Command::ResolveDuplicate(id, decision));
        });
        w.window.present();
        d.present(Some(&w.window));
    }

    /// Visible, cancellable countdown before a dangerous post-queue action.
    fn shutdown_countdown(self: &Rc<Self>) {
        let w = self.ensure_window();
        let s = self.settings.borrow().shutdown.clone();
        let remaining = Rc::new(Cell::new(s.countdown_secs.max(5)));
        let d = adw::AlertDialog::builder()
            .heading(format!("{} in {} s", s.action.label(), remaining.get()))
            .body("All downloads finished. Cancel to keep the system running.")
            .build();
        d.add_response("cancel", "Cancel");
        d.add_response("now", &format!("{} now", s.action.label()));
        d.set_response_appearance("now", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let fired = Rc::new(Cell::new(false));
        let cmd = s.action.command(&s.custom_command);
        let execute = {
            let fired = fired.clone();
            let cmd = cmd.clone();
            let app = self.clone();
            Rc::new(move || {
                if fired.replace(true) {
                    return;
                }
                app.queue.send(Command::Flush);
                tracing::info!("executing post-queue action: {:?}", cmd);
                let _ = std::process::Command::new(&cmd[0]).args(&cmd[1..]).spawn();
            })
        };
        {
            let execute = execute.clone();
            let fired = fired.clone();
            d.connect_response(None, move |_, r| {
                if r == "now" {
                    execute();
                } else {
                    fired.set(true); // cancelled
                }
            });
        }
        {
            let d = d.clone();
            let remaining = remaining.clone();
            let label = s.action.label().to_string();
            let fired = fired.clone();
            glib::timeout_add_local(std::time::Duration::from_secs(1), move || {
                if fired.get() {
                    return glib::ControlFlow::Break;
                }
                let n = remaining.get().saturating_sub(1);
                remaining.set(n);
                d.set_heading(Some(&format!("{label} in {n} s")));
                if n == 0 {
                    d.close();
                    execute();
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        }
        w.window.present();
        d.present(Some(&w.window));
    }
}
