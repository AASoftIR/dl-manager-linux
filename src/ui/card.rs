//! Queue item widget: animated card (or compact row) bound to a `Job`.

use crate::model::{Job, JobState, Progress};
use crate::queue::{Command, QueueHandle};
use crate::util::{format_bytes, format_eta, format_speed};
use gtk::prelude::*;
use std::cell::Cell;

#[derive(Clone)]
pub struct JobCard {
    pub row: gtk::ListBoxRow,
    revealer: gtk::Revealer,
    card: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    pill: gtk::Label,
    meta: gtk::Label,
    speed: gtk::Label,
    error: gtk::Label,
    progress: gtk::ProgressBar,
    pause: gtk::Button,
    resume: gtk::Button,
    cancel: gtk::Button,
    retry: gtk::Button,
    state: std::rc::Rc<Cell<JobState>>,
    last_class: std::rc::Rc<std::cell::RefCell<String>>,
    compact: bool,
}

impl JobCard {
    pub fn new(job: &Job, queue: QueueHandle, compact: bool) -> Self {
        let id = job.id;
        let icon = gtk::Image::from_icon_name(job.kind.icon_name());
        icon.add_css_class("ft-kind-icon");
        icon.set_valign(gtk::Align::Center);

        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .single_line_mode(true)
            .build();
        title.add_css_class("ft-title");

        let pill = gtk::Label::new(None);
        pill.add_css_class("ft-pill");
        pill.set_valign(gtk::Align::Center);

        let meta = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        meta.add_css_class("ft-meta");
        let speed = gtk::Label::builder().xalign(1.0).build();
        speed.add_css_class("ft-meta");
        let error = gtk::Label::builder().xalign(0.0).wrap(true).visible(false).build();
        error.add_css_class("ft-error");

        let progress = gtk::ProgressBar::new();
        progress.add_css_class("ft-progress");
        progress.set_hexpand(!compact);

        let mk = |icon: &str, tip: &str| {
            let b = gtk::Button::from_icon_name(icon);
            b.add_css_class("flat");
            b.add_css_class("circular");
            b.set_tooltip_text(Some(tip));
            b.set_valign(gtk::Align::Center);
            b
        };
        let pause = mk("media-playback-pause-symbolic", "Pause");
        let resume = mk("media-playback-start-symbolic", "Resume");
        let cancel = mk("process-stop-symbolic", "Cancel");
        let retry = mk("view-refresh-symbolic", "Retry");
        {
            let q = queue.clone();
            pause.connect_clicked(move |_| q.send(Command::Pause(id)));
            let q = queue.clone();
            resume.connect_clicked(move |_| q.send(Command::Resume(id)));
            let q = queue.clone();
            cancel.connect_clicked(move |_| q.send(Command::Cancel(id)));
            let q = queue.clone();
            retry.connect_clicked(move |_| q.send(Command::Retry(id)));
        }

        // context menu
        let menu = gio::Menu::new();
        let target = id.to_string().to_variant();
        let add = |menu: &gio::Menu, label: &str, action: &str| {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some(action), Some(&target));
            menu.append_item(&item);
        };
        add(&menu, "Open folder", "win.open-folder");
        add(&menu, "Copy URL", "win.copy-url");
        add(&menu, "Show log", "win.show-log");
        let prio = gio::Menu::new();
        for (label, p) in [("Urgent", 3), ("High", 2), ("Normal", 1), ("Low", 0)] {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some("win.set-priority"), Some(&format!("{id}|{p}").to_variant()));
            prio.append_item(&item);
        }
        menu.append_submenu(Some("Priority"), &prio);
        let danger = gio::Menu::new();
        add(&danger, "Remove from list", "win.remove");
        add(&danger, "Remove and delete file", "win.remove-delete");
        menu.append_section(None, &danger);
        let more = gtk::MenuButton::builder().icon_name("view-more-symbolic").menu_model(&menu).valign(gtk::Align::Center).build();
        more.add_css_class("flat");
        more.add_css_class("circular");

        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("ft-card");
        if compact {
            card.add_css_class("compact");
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let small_icon = gtk::Image::from_icon_name(job.kind.icon_name());
            small_icon.set_valign(gtk::Align::Center);
            line.append(&small_icon);
            title.set_width_chars(20);
            line.append(&title);
            line.append(&pill);
            progress.set_valign(gtk::Align::Center);
            progress.set_size_request(140, -1);
            line.append(&progress);
            speed.set_width_chars(11);
            line.append(&speed);
            for b in [&pause, &resume, &retry, &cancel] {
                line.append(b);
            }
            line.append(&more);
            card.append(&line);
            card.append(&error);
        } else {
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            head.append(&icon);
            let titles = gtk::Box::new(gtk::Orientation::Vertical, 2);
            titles.set_hexpand(true);
            titles.set_valign(gtk::Align::Center);
            let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            title_row.append(&title);
            title_row.append(&pill);
            titles.append(&title_row);
            let src = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).label(&job.source).build();
            src.add_css_class("ft-meta");
            titles.append(&src);
            head.append(&titles);
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            actions.set_valign(gtk::Align::Center);
            for b in [&pause, &resume, &retry, &cancel] {
                actions.append(b);
            }
            actions.append(&more);
            head.append(&actions);
            card.append(&head);
            card.append(&progress);
            let foot = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            foot.append(&meta);
            foot.append(&speed);
            card.append(&foot);
            card.append(&error);
        }

        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(260)
            .reveal_child(false)
            .child(&card)
            .build();
        let row = gtk::ListBoxRow::builder().activatable(false).selectable(false).child(&revealer).build();
        row.set_widget_name(&id.to_string());

        let this = Self {
            row,
            revealer,
            card,
            icon,
            title,
            pill,
            meta,
            speed,
            error,
            progress,
            pause,
            resume,
            cancel,
            retry,
            state: std::rc::Rc::new(Cell::new(job.state)),
            last_class: std::rc::Rc::new(std::cell::RefCell::new(String::new())),
            compact,
        };
        this.update(job);
        this
    }

    pub fn reveal(&self) {
        let r = self.revealer.clone();
        glib::idle_add_local_once(move || r.set_reveal_child(true));
    }

    /// Animate out, then run `done` (used to remove the row).
    pub fn dismiss<F: Fn() + 'static>(&self, done: F) {
        self.revealer.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        self.revealer.set_reveal_child(false);
        glib::timeout_add_local_once(std::time::Duration::from_millis(280), done);
    }

    pub fn state(&self) -> JobState {
        self.state.get()
    }

    pub fn update(&self, job: &Job) {
        self.state.set(job.state);
        self.title.set_text(&job.display_name());
        self.title.set_tooltip_text(Some(&job.source));
        self.pill.set_text(&job.state.label().to_uppercase());
        self.icon.set_icon_name(Some(job.kind.icon_name()));

        // swap state css class on card + pill
        let new_class = job.state.css_class().to_string();
        let mut last = self.last_class.borrow_mut();
        if *last != new_class {
            if !last.is_empty() {
                self.card.remove_css_class(&last);
                self.pill.remove_css_class(&last);
            }
            self.card.add_css_class(&new_class);
            self.pill.add_css_class(&new_class);
            *last = new_class;
        }

        self.pause.set_visible(job.can_pause());
        self.resume.set_visible(job.state == JobState::Paused);
        self.retry.set_visible(matches!(job.state, JobState::Failed | JobState::Cancelled));
        self.cancel.set_visible(!job.state.is_terminal());

        match &job.error {
            Some(e) if matches!(job.state, JobState::Failed) => {
                self.error.set_text(e);
                self.error.set_visible(true);
            }
            _ => self.error.set_visible(false),
        }

        match job.state {
            JobState::Completed => {
                self.progress.set_fraction(1.0);
                self.speed.set_text("");
                self.meta.set_text(&format!(
                    "{} · {} · {}",
                    job.total_size.map(format_bytes).unwrap_or_default(),
                    job.destination_dir.display(),
                    job.completed_at.map(|t| t.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string()).unwrap_or_default()
                ));
            }
            JobState::Running | JobState::Verifying => {
                // live values arrive via progress(); keep the static parts fresh
                if job.total_size.is_none() {
                    self.progress.pulse();
                }
            }
            _ => {
                self.progress.set_fraction(job.fraction());
                self.speed.set_text("");
                let mut parts = vec![];
                if let Some(t) = job.total_size {
                    parts.push(format!("{} / {}", format_bytes(job.downloaded), format_bytes(t)));
                } else if job.downloaded > 0 {
                    parts.push(format_bytes(job.downloaded));
                }
                if job.state == JobState::Scheduled {
                    if let Some(t) = job.scheduled_at {
                        parts.push(format!("starts {}", t.with_timezone(&chrono::Local).format("%b %d %H:%M")));
                    }
                }
                if job.retries > 0 {
                    parts.push(format!("retry {}/{}", job.retries, job.max_retries));
                }
                parts.push(job.priority.label().to_string());
                if job.state == JobState::Paused && job.resumable == Some(false) {
                    parts.push("resume restarts (no range support)".into());
                }
                self.meta.set_text(&parts.join(" · "));
            }
        }
        if self.compact {
            self.meta.set_visible(false);
        }
    }

    pub fn progress(&self, job: &Job, p: &Progress) {
        if p.total.is_some() {
            self.progress.set_fraction(p.fraction());
        } else {
            self.progress.pulse();
        }
        self.speed.set_text(&format_speed(p.speed));
        let total = p.total.map(format_bytes).unwrap_or_else(|| "?".into());
        let pct = p.total.map(|_| format!("{:.1}%", p.fraction() * 100.0)).unwrap_or_default();
        let mut s = format!("{} / {} {} · ETA {} · avg {}", format_bytes(p.downloaded), total, pct, format_eta(p.eta_secs), format_speed(p.avg_speed));
        if job.segments > 1 && job.resumable == Some(true) && job.kind == crate::model::JobKind::Http {
            s.push_str(&format!(" · {} segments", job.segments));
        }
        if job.retries > 0 {
            s.push_str(&format!(" · retry {}/{}", job.retries, job.max_retries));
        }
        if self.compact {
            self.speed.set_tooltip_text(Some(&s));
        } else {
            self.meta.set_text(&s);
        }
    }
}
