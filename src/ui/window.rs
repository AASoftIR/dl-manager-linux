//! Main application window.

use super::card::JobCard;
use super::chart::SpeedChart;
use super::history::HistoryPage;
use super::App;
use crate::config::Layout;
use crate::model::*;
use crate::queue::Command;
use adw::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub struct MainWindow {
    pub window: adw::ApplicationWindow,
    app: Rc<App>,
    toasts: adw::ToastOverlay,
    view_stack: adw::ViewStack,
    queue_stack: gtk::Stack,
    list: gtk::ListBox,
    cards: RefCell<HashMap<JobId, JobCard>>,
    chart: SpeedChart,
    chart_revealer: gtk::Revealer,
    speed_pill: gtk::Label,
    stats: gtk::Label,
    search_bar: gtk::SearchBar,
    search: gtk::SearchEntry,
    state_filter: gtk::DropDown,
    layout: Cell<Layout>,
    history: HistoryPage,
    open_log: RefCell<Option<(JobId, gtk::TextBuffer)>>,
    last_offered: RefCell<String>,
}

/// Drop target accepting URL strings and files from browsers / file managers.
pub fn url_drop_target(app: Rc<App>) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
    target.set_types(&[gdk::FileList::static_type(), glib::Type::STRING]);
    target.connect_drop(move |t, value, _, _| {
        if let Some(w) = t.widget() {
            w.remove_css_class("ft-drop-active");
        }
        let mut sources: Vec<String> = vec![];
        if let Ok(list) = value.get::<gdk::FileList>() {
            for f in list.files() {
                if let Some(p) = f.path() {
                    sources.push(p.to_string_lossy().to_string());
                } else {
                    sources.push(f.uri().to_string());
                }
            }
        } else if let Ok(text) = value.get::<String>() {
            sources.extend(text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()));
        }
        let urls: Vec<String> = sources.into_iter().filter(|s| crate::util::looks_like_url(s) || crate::engine::local::is_local_source(s)).collect();
        if urls.is_empty() {
            return false;
        }
        let req = crate::ipc::IpcRequest { action: "add".into(), url: Some(urls.join(" ")), interactive: true, ..Default::default() };
        super::add_dialog::show(app.clone(), Some(req));
        true
    });
    target.connect_enter(|t, _, _| {
        if let Some(w) = t.widget() {
            w.add_css_class("ft-drop-active");
        }
        gdk::DragAction::COPY
    });
    target.connect_leave(|t| {
        if let Some(w) = t.widget() {
            w.remove_css_class("ft-drop-active");
        }
    });
    target
}

impl MainWindow {
    pub fn new(app: Rc<App>) -> Rc<Self> {
        let settings = app.settings.borrow().clone();
        let window = adw::ApplicationWindow::builder()
            .application(&app.gtk_app)
            .title("FlowTransfer")
            .default_width(980)
            .default_height(700)
            .width_request(360)
            .height_request(420)
            .icon_name(super::APP_ID)
            .build();

        // ---- header ---------------------------------------------------------------
        let header = adw::HeaderBar::new();
        let add_btn = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text("Add download (Ctrl+N)").action_name("app.add").build();
        add_btn.add_css_class("suggested-action");
        let paste_btn = gtk::Button::builder().icon_name("edit-paste-symbolic").tooltip_text("Add from clipboard (Ctrl+Shift+V)").action_name("app.paste").build();
        header.pack_start(&add_btn);
        header.pack_start(&paste_btn);

        let view_stack = adw::ViewStack::new();
        let switcher = adw::ViewSwitcher::builder().stack(&view_stack).policy(adw::ViewSwitcherPolicy::Wide).build();
        header.set_title_widget(Some(&switcher));

        let menu = gio::Menu::new();
        let sec = gio::Menu::new();
        sec.append(Some("Pause all"), Some("app.pause-all"));
        sec.append(Some("Resume all"), Some("app.resume-all"));
        sec.append(Some("Clear finished"), Some("app.clear-finished"));
        menu.append_section(None, &sec);
        let sec = gio::Menu::new();
        sec.append(Some("Mini mode"), Some("app.mini"));
        sec.append(Some("Toggle compact layout"), Some("app.toggle-layout"));
        sec.append(Some("Preferences"), Some("app.preferences"));
        menu.append_section(None, &sec);
        let sec = gio::Menu::new();
        sec.append(Some("Keyboard shortcuts"), Some("app.shortcuts"));
        sec.append(Some("About FlowTransfer"), Some("app.about"));
        sec.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &sec);
        let menu_btn = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).primary(true).build();
        header.pack_end(&menu_btn);
        let speed_pill = gtk::Label::new(Some("idle"));
        speed_pill.add_css_class("ft-speed-pill");
        speed_pill.add_css_class("idle");
        header.pack_end(&speed_pill);
        let search_toggle = gtk::ToggleButton::builder().icon_name("system-search-symbolic").tooltip_text("Search (Ctrl+F)").build();
        header.pack_end(&search_toggle);

        // ---- queue page -----------------------------------------------------------------
        let queue_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let search_bar = gtk::SearchBar::builder().show_close_button(false).build();
        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let search = gtk::SearchEntry::builder().placeholder_text("Filter queue…").hexpand(true).build();
        let state_filter = gtk::DropDown::from_strings(&["All", "Active", "Paused", "Queued", "Completed", "Failed"]);
        search_row.append(&search);
        search_row.append(&state_filter);
        search_bar.set_child(Some(&search_row));
        search_bar.connect_entry(&search);
        search_bar.set_key_capture_widget(Some(&window));
        search_toggle.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().sync_create().build();
        queue_box.append(&search_bar);

        let chart = SpeedChart::new();
        let chart_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        chart_box.set_margin_start(16);
        chart_box.set_margin_end(16);
        chart_box.set_margin_top(12);
        let stats = gtk::Label::builder().xalign(0.0).build();
        stats.add_css_class("ft-meta");
        chart_box.append(&chart.widget);
        chart_box.append(&stats);
        let chart_revealer = gtk::Revealer::builder().transition_type(gtk::RevealerTransitionType::SlideDown).reveal_child(false).child(&adw::Clamp::builder().maximum_size(980).child(&chart_box).build()).build();
        queue_box.append(&chart_revealer);

        let list = gtk::ListBox::new();
        list.add_css_class("ft-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_margin_start(16);
        list.set_margin_end(16);
        list.set_margin_top(12);
        list.set_margin_bottom(16);
        let list_scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&adw::Clamp::builder().maximum_size(980).child(&list).build()).build();

        let empty = Self::build_empty_state(&app);
        let queue_stack = gtk::Stack::new();
        queue_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        queue_stack.set_vexpand(true);
        queue_stack.add_named(&empty, Some("empty"));
        queue_stack.add_named(&list_scroller, Some("list"));
        queue_box.append(&queue_stack);
        view_stack.add_titled_with_icon(&queue_box, Some("queue"), "Queue", "folder-download-symbolic");

        let history = HistoryPage::new(app.clone());
        view_stack.add_titled_with_icon(&history.root, Some("history"), "History", "document-open-recent-symbolic");

        let toasts = adw::ToastOverlay::new();
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&header);
        tv.set_content(Some(&view_stack));
        let bottom = adw::ViewSwitcherBar::builder().stack(&view_stack).build();
        tv.add_bottom_bar(&bottom);
        toasts.set_child(Some(&tv));
        window.set_content(Some(&toasts));

        // Narrow-window adaptivity
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 620.0, adw::LengthUnit::Sp));
        bp.add_setter(&bottom, "reveal", Some(&true.to_value()));
        bp.add_setter(&header, "title-widget", Some(&None::<gtk::Widget>.to_value()));
        window.add_breakpoint(bp);

        window.add_controller(url_drop_target(app.clone()));

        let this = Rc::new(Self {
            window: window.clone(),
            app: app.clone(),
            toasts,
            view_stack: view_stack.clone(),
            queue_stack,
            list: list.clone(),
            cards: RefCell::new(HashMap::new()),
            chart,
            chart_revealer,
            speed_pill,
            stats,
            search_bar,
            search: search.clone(),
            state_filter: state_filter.clone(),
            layout: Cell::new(settings.layout),
            history,
            open_log: RefCell::new(None),
            last_offered: RefCell::new(String::new()),
        });

        // Filtering
        {
            let app = app.clone();
            let sf = state_filter.clone();
            let se = search.clone();
            list.set_filter_func(move |row| {
                let Ok(id) = row.widget_name().parse::<JobId>() else { return true };
                let jobs = app.jobs.borrow();
                let Some(job) = jobs.get(&id) else { return true };
                let q = se.text().to_lowercase();
                if !q.is_empty() && !job.display_name().to_lowercase().contains(&q) && !job.source.to_lowercase().contains(&q) {
                    return false;
                }
                match sf.selected() {
                    1 => job.state.is_active(),
                    2 => job.state == JobState::Paused,
                    3 => matches!(job.state, JobState::Queued | JobState::Scheduled),
                    4 => job.state == JobState::Completed,
                    5 => matches!(job.state, JobState::Failed | JobState::Cancelled),
                    _ => true,
                }
            });
            let l = list.clone();
            search.connect_search_changed(move |_| l.invalidate_filter());
            let l = list.clone();
            state_filter.connect_selected_notify(move |_| l.invalidate_filter());
        }
        {
            let h = this.history.clone();
            view_stack.connect_visible_child_name_notify(move |s| {
                if s.visible_child_name().as_deref() == Some("history") {
                    h.refresh();
                }
            });
        }
        // Clipboard detection (opt-in) when the window gains focus.
        {
            let app = app.clone();
            window.connect_is_active_notify(move |w| {
                if w.is_active() && app.settings.borrow().clipboard_detection {
                    app.paste_from_clipboard(false);
                }
            });
        }
        // Hide-to-tray on close when a tray icon exists.
        {
            let app = app.clone();
            window.connect_close_request(move |w| {
                if app.hide_on_close() {
                    w.set_visible(false);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        this.install_window_actions();
        this.update_empty_state();
        this
    }

    fn build_empty_state(app: &Rc<App>) -> gtk::Widget {
        let page = adw::StatusPage::builder()
            .icon_name("folder-download-symbolic")
            .title("Nothing in the queue")
            .description("Drop links anywhere in this window, paste them, or send them from your browser.")
            .build();
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 14);
        inner.set_halign(gtk::Align::Center);
        let btn = gtk::Button::with_label("Add download");
        btn.add_css_class("pill");
        btn.add_css_class("suggested-action");
        btn.set_action_name(Some("app.add"));
        inner.append(&btn);
        let hint = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hint.set_halign(gtk::Align::Center);
        for (k, v) in [("Ctrl+N", "add"), ("Ctrl+Shift+V", "paste"), ("Ctrl+M", "mini mode"), ("Ctrl+?", "all shortcuts")] {
            let kb = gtk::Label::new(Some(k));
            kb.add_css_class("ft-kbd");
            let l = gtk::Label::new(Some(v));
            l.add_css_class("ft-meta");
            hint.append(&kb);
            hint.append(&l);
        }
        inner.append(&hint);
        let drop = gtk::Label::new(Some("Drag & drop zone"));
        drop.add_css_class("ft-drop-hint");
        drop.add_css_class("ft-meta");
        drop.set_margin_top(6);
        drop.add_controller(url_drop_target(app.clone()));
        inner.append(&drop);
        page.set_child(Some(&inner));
        page.upcast()
    }

    fn install_window_actions(self: &Rc<Self>) {
        let add = |name: &str, f: Box<dyn Fn(&Rc<Self>, String)>| {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let this = self.clone();
            action.connect_activate(move |_, v| {
                if let Some(s) = v.and_then(|v| v.get::<String>()) {
                    f(&this, s);
                }
            });
            self.window.add_action(&action);
        };
        let job_of = |this: &Rc<Self>, id: &str| -> Option<Job> { id.parse::<JobId>().ok().and_then(|id| this.app.jobs.borrow().get(&id).cloned()) };
        add("open-folder", Box::new(move |this, id| {
            if let Some(j) = job_of(this, &id) {
                super::open_folder(&j.final_path().unwrap_or(j.destination_dir.clone()));
            }
        }));
        add("copy-url", Box::new(move |this, id| {
            if let Some(j) = job_of(this, &id) {
                this.window.clipboard().set_text(&j.source);
                this.toast("URL copied");
            }
        }));
        add("show-log", Box::new(|this, id| {
            if let Ok(id) = id.parse::<JobId>() {
                this.show_log(id);
            }
        }));
        add("set-priority", Box::new(|this, arg| {
            if let Some((id, p)) = arg.split_once('|') {
                if let (Ok(id), Ok(p)) = (id.parse::<JobId>(), p.parse::<u32>()) {
                    this.app.queue.send(Command::SetPriority(id, Priority::from_index(p)));
                }
            }
        }));
        add("remove", Box::new(|this, id| {
            if let Ok(id) = id.parse::<JobId>() {
                this.app.queue.send(Command::Remove { id, delete_file: false });
            }
        }));
        add("remove-delete", Box::new(|this, id| {
            let Ok(id) = id.parse::<JobId>() else { return };
            let Some(j) = this.app.jobs.borrow().get(&id).cloned() else { return };
            let d = adw::AlertDialog::builder().heading("Delete file?").body(format!("“{}” will be removed from the list and deleted from disk.", j.display_name())).build();
            d.add_response("cancel", "Cancel");
            d.add_response("delete", "Delete");
            d.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            d.set_default_response(Some("cancel"));
            d.set_close_response("cancel");
            let q = this.app.queue.clone();
            d.connect_response(None, move |_, r| {
                if r == "delete" {
                    q.send(Command::Remove { id, delete_file: true });
                }
            });
            d.present(Some(&this.window));
        }));
    }

    // ---- public API used by App -----------------------------------------------------

    pub fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(3);
        self.toasts.add_toast(t);
    }

    pub fn show_page(&self, name: &str) {
        self.view_stack.set_visible_child_name(name);
    }

    pub fn focus_search(&self) {
        self.show_page("queue");
        self.search_bar.set_search_mode(true);
        self.search.grab_focus();
    }

    pub fn offer_clipboard_url(self: &Rc<Self>, url: String) {
        if *self.last_offered.borrow() == url {
            return;
        }
        if self.app.jobs.borrow().values().any(|j| crate::util::normalize_url(&j.source) == crate::util::normalize_url(&url)) {
            return;
        }
        *self.last_offered.borrow_mut() = url.clone();
        let t = adw::Toast::new(&format!("Link in clipboard: {}", crate::util::filename_from_url(&url).unwrap_or_else(|| url.clone())));
        t.set_button_label(Some("Add"));
        t.set_timeout(6);
        let app = self.app.clone();
        t.connect_button_clicked(move |_| {
            let req = crate::ipc::IpcRequest { action: "add".into(), url: Some(url.clone()), interactive: true, ..Default::default() };
            super::add_dialog::show(app.clone(), Some(req));
        });
        self.toasts.add_toast(t);
    }

    pub fn add_card(&self, job: &Job, animate: bool) {
        if self.cards.borrow().contains_key(&job.id) {
            self.update_card(job);
            return;
        }
        let card = JobCard::new(job, self.app.queue.clone(), self.layout.get() == Layout::Compact);
        self.list.append(&card.row);
        if animate {
            card.reveal();
        } else {
            card.reveal();
        }
        self.cards.borrow_mut().insert(job.id, card);
        self.update_empty_state();
    }

    pub fn update_card(&self, job: &Job) {
        if let Some(c) = self.cards.borrow().get(&job.id) {
            c.update(job);
        } else {
            self.add_card(job, true);
            return;
        }
        self.list.invalidate_filter();
        self.update_stats();
    }

    pub fn remove_card(&self, id: JobId) {
        if let Some(c) = self.cards.borrow_mut().remove(&id) {
            let list = self.list.clone();
            let row = c.row.clone();
            c.dismiss(move || list.remove(&row));
        }
        self.update_empty_state();
    }

    pub fn progress(&self, job: &Job, p: &Progress) {
        if let Some(c) = self.cards.borrow().get(&job.id) {
            c.progress(job, p);
        }
    }

    pub fn append_log(&self, id: JobId, line: &str) {
        if let Some((open_id, buf)) = self.open_log.borrow().as_ref() {
            if *open_id == id {
                let mut end = buf.end_iter();
                buf.insert(&mut end, &format!("{line}\n"));
            }
        }
    }

    pub fn set_global_speed(&self, speed: f64, active: usize, queued: usize) {
        if active == 0 {
            self.speed_pill.set_text(if queued > 0 { "waiting" } else { "idle" });
            self.speed_pill.add_css_class("idle");
        } else {
            self.speed_pill.set_text(&format!("↓ {}", crate::util::format_speed(speed)));
            self.speed_pill.remove_css_class("idle");
        }
        self.chart.push(speed);
        if self.chart.has_data() && (active > 0 || speed > 0.0) {
            self.chart_revealer.set_reveal_child(true);
        }
        self.update_stats();
    }

    fn update_stats(&self) {
        let jobs = self.app.jobs.borrow();
        let (mut active, mut queued, mut paused, mut done, mut failed) = (0, 0, 0, 0, 0);
        for j in jobs.values() {
            match j.state {
                JobState::Running | JobState::Verifying => active += 1,
                JobState::Queued | JobState::Scheduled => queued += 1,
                JobState::Paused => paused += 1,
                JobState::Completed => done += 1,
                JobState::Failed | JobState::Cancelled => failed += 1,
            }
        }
        let limit = self.app.settings.borrow().global_speed_limit;
        let mut s = format!("{active} active · {queued} queued · {paused} paused · {done} completed · {failed} failed");
        if limit > 0 {
            s.push_str(&format!(" · limit {}", crate::util::format_speed(limit as f64)));
        }
        self.stats.set_text(&s);
        if active == 0 && queued == 0 {
            // collapse the chart a little later so the final sample is visible
            let r = self.chart_revealer.clone();
            glib::timeout_add_local_once(std::time::Duration::from_secs(8), move || {
                r.set_reveal_child(false);
            });
        }
    }

    fn update_empty_state(&self) {
        let empty = self.cards.borrow().is_empty();
        self.queue_stack.set_visible_child_name(if empty { "empty" } else { "list" });
        self.update_stats();
    }

    /// Rebuild all cards (layout change or initial load).
    pub fn rebuild(&self, layout: Layout) {
        self.layout.set(layout);
        self.cards.borrow_mut().clear();
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let mut jobs: Vec<Job> = self.app.jobs.borrow().values().cloned().collect();
        jobs.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        for j in jobs {
            self.add_card(&j, false);
        }
        self.update_empty_state();
    }

    fn show_log(self: &Rc<Self>, id: JobId) {
        let Some(job) = self.app.jobs.borrow().get(&id).cloned() else { return };
        let dialog = adw::Dialog::builder().title(format!("Log — {}", job.display_name())).content_width(720).content_height(480).build();
        let tv = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy.set_tooltip_text(Some("Copy log"));
        header.pack_start(&copy);
        tv.add_top_bar(&header);
        let buffer = gtk::TextBuffer::new(None);
        let view = gtk::TextView::builder().buffer(&buffer).editable(false).monospace(true).wrap_mode(gtk::WrapMode::WordChar).cursor_visible(false).build();
        let sw = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        sw.add_css_class("ft-log");
        tv.set_content(Some(&sw));
        dialog.set_child(Some(&tv));
        {
            let b = buffer.clone();
            let w = self.window.clone();
            copy.connect_clicked(move |_| {
                let text = b.text(&b.start_iter(), &b.end_iter(), false);
                w.clipboard().set_text(&text);
            });
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.app.queue.send(Command::GetLog(id, tx));
        let b = buffer.clone();
        let header_lines = format!("# {} {}\n# source: {}\n# destination: {}\n\n", job.kind.label(), job.state.label(), job.source, job.destination_dir.display());
        glib::spawn_future_local(async move {
            if let Ok(lines) = rx.await {
                b.set_text(&format!("{header_lines}{}\n", lines.join("\n")));
            }
        });
        *self.open_log.borrow_mut() = Some((id, buffer));
        let this = self.clone();
        dialog.connect_closed(move |_| {
            *this.open_log.borrow_mut() = None;
        });
        dialog.present(Some(&self.window));
    }
}
