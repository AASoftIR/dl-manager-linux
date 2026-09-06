//! History page with search / state filter and per-entry actions.

use super::App;
use crate::db::HistoryFilter;
use crate::model::{HistoryEntry, Job, JobState};
use crate::queue::Command;
use adw::prelude::*;
use std::rc::Rc;

#[derive(Clone)]
pub struct HistoryPage {
    pub root: gtk::Box,
    pub search: gtk::SearchEntry,
    filter: gtk::DropDown,
    list: gtk::ListBox,
    empty: adw::StatusPage,
    stack: gtk::Stack,
    app: Rc<App>,
}

impl HistoryPage {
    pub fn new(app: Rc<App>) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.set_margin_top(12);
        root.set_margin_start(16);
        root.set_margin_end(16);
        root.set_margin_bottom(12);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let search = gtk::SearchEntry::builder().placeholder_text("Search history…").hexpand(true).build();
        let filter = gtk::DropDown::from_strings(&["All", "Completed", "Failed", "Cancelled"]);
        let clear = gtk::Button::with_label("Clear");
        clear.add_css_class("destructive-action");
        clear.add_css_class("flat");
        bar.append(&search);
        bar.append(&filter);
        bar.append(&clear);
        root.append(&bar);

        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&adw::Clamp::builder().maximum_size(980).child(&list).build()).build();
        let empty = adw::StatusPage::builder().icon_name("document-open-recent-symbolic").title("No history yet").description("Finished, failed and cancelled transfers appear here.").vexpand(true).build();
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&scroller, Some("list"));
        root.append(&stack);

        let page = Self { root, search, filter, list, empty, stack, app };
        {
            let p = page.clone();
            page.search.connect_search_changed(move |_| p.refresh());
            let p = page.clone();
            page.filter.connect_selected_notify(move |_| p.refresh());
            let p = page.clone();
            clear.connect_clicked(move |b| {
                let d = adw::AlertDialog::builder().heading("Clear history?").body("This removes all history entries. Files on disk are not touched.").build();
                d.add_response("cancel", "Cancel");
                d.add_response("clear", "Clear");
                d.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
                d.set_default_response(Some("cancel"));
                let p = p.clone();
                d.connect_response(None, move |_, r| {
                    if r == "clear" {
                        p.app.queue.send(Command::ClearHistory);
                        p.refresh();
                    }
                });
                d.present(Some(b));
            });
        }
        page
    }

    pub fn refresh(&self) {
        let state = match self.filter.selected() {
            1 => Some(JobState::Completed),
            2 => Some(JobState::Failed),
            3 => Some(JobState::Cancelled),
            _ => None,
        };
        let f = HistoryFilter { query: self.search.text().to_string(), state, limit: 500 };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.app.queue.send(Command::ListHistory(f, tx));
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(entries) = rx.await {
                this.populate(entries);
            }
        });
    }

    fn populate(&self, entries: Vec<HistoryEntry>) {
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        if entries.is_empty() {
            self.empty.set_title(if self.search.text().is_empty() { "No history yet" } else { "No matches" });
            self.stack.set_visible_child_name("empty");
            return;
        }
        self.stack.set_visible_child_name("list");
        for e in entries {
            let name = e.path.as_ref().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| e.source.clone());
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&name)).build();
            let mut sub = vec![e.finished_at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(), e.kind.label().to_string()];
            if let Some(s) = e.size {
                sub.push(crate::util::format_bytes(s));
            }
            if e.duration_secs > 0 {
                sub.push(crate::util::format_duration(e.duration_secs));
            }
            if let Some(err) = &e.error {
                sub.push(err.clone());
            }
            row.set_subtitle(&glib::markup_escape_text(&sub.join(" · ")));
            row.set_tooltip_text(Some(&e.source));
            let pill = gtk::Label::new(Some(&e.state.label().to_uppercase()));
            pill.add_css_class("ft-pill");
            pill.add_css_class(e.state.css_class());
            pill.set_valign(gtk::Align::Center);
            row.add_prefix(&pill);

            let open = gtk::Button::from_icon_name("folder-open-symbolic");
            open.set_tooltip_text(Some("Open folder"));
            open.add_css_class("flat");
            open.set_valign(gtk::Align::Center);
            open.set_sensitive(e.path.as_ref().map(|p| p.exists()).unwrap_or(false));
            {
                let path = e.path.clone();
                open.connect_clicked(move |_| {
                    if let Some(p) = &path {
                        super::open_folder(p);
                    }
                });
            }
            let again = gtk::Button::from_icon_name("view-refresh-symbolic");
            again.set_tooltip_text(Some("Download again"));
            again.add_css_class("flat");
            again.set_valign(gtk::Align::Center);
            {
                let app = self.app.clone();
                let e2 = e.clone();
                again.connect_clicked(move |_| {
                    let dir = e2.path.as_ref().and_then(|p| p.parent().map(|x| x.to_path_buf())).unwrap_or_else(|| app.settings.borrow().download_dir.clone());
                    let mut job = Job::new(e2.kind, e2.source.clone(), dir);
                    if e2.kind == crate::model::JobKind::Media {
                        job.media = Some(Default::default());
                    }
                    app.queue.send(Command::Add(job));
                    app.show_queue();
                });
            }
            let del = gtk::Button::from_icon_name("user-trash-symbolic");
            del.set_tooltip_text(Some("Remove entry"));
            del.add_css_class("flat");
            del.set_valign(gtk::Align::Center);
            {
                let app = self.app.clone();
                let list = self.list.clone();
                let row_c = row.clone();
                let id = e.id;
                del.connect_clicked(move |_| {
                    app.queue.send(Command::DeleteHistory(id));
                    list.remove(&row_c);
                });
            }
            row.add_suffix(&open);
            row.add_suffix(&again);
            row.add_suffix(&del);
            self.list.append(&row);
        }
    }
}
