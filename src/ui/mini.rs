//! Mini mode: a tiny always-visible window with the global speed and progress.

use super::App;
use crate::queue::Command;
use adw::prelude::*;
use std::rc::Rc;

#[derive(Clone)]
pub struct MiniWindow {
    pub window: adw::Window,
    speed: gtk::Label,
    status: gtk::Label,
    bar: gtk::ProgressBar,
}

impl MiniWindow {
    pub fn new(app: Rc<App>) -> Self {
        let window = adw::Window::builder().application(&app.gtk_app).title("FlowTransfer").default_width(300).default_height(120).resizable(false).build();
        let tv = adw::ToolbarView::new();
        let header = adw::HeaderBar::builder().show_title(false).build();
        header.add_css_class("flat");
        let expand = gtk::Button::from_icon_name("view-fullscreen-symbolic");
        expand.set_tooltip_text(Some("Back to full window (Ctrl+M)"));
        expand.add_css_class("flat");
        {
            let app = app.clone();
            expand.connect_clicked(move |_| app.toggle_mini());
        }
        let add = gtk::Button::from_icon_name("list-add-symbolic");
        add.add_css_class("flat");
        add.set_tooltip_text(Some("Add download"));
        {
            let app = app.clone();
            add.connect_clicked(move |_| {
                app.show_main();
                super::add_dialog::show(app.clone(), None);
            });
        }
        header.pack_start(&add);
        header.pack_end(&expand);
        tv.add_top_bar(&header);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.add_css_class("ft-mini");
        let speed = gtk::Label::builder().xalign(0.0).label("0 B/s").build();
        speed.add_css_class("ft-mini-speed");
        let status = gtk::Label::builder().xalign(0.0).label("Idle").build();
        status.add_css_class("ft-meta");
        let bar = gtk::ProgressBar::new();
        bar.add_css_class("ft-progress");
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let pause = gtk::Button::from_icon_name("media-playback-pause-symbolic");
        pause.add_css_class("flat");
        pause.set_tooltip_text(Some("Pause all"));
        let resume = gtk::Button::from_icon_name("media-playback-start-symbolic");
        resume.add_css_class("flat");
        resume.set_tooltip_text(Some("Resume all"));
        {
            let q = app.queue.clone();
            pause.connect_clicked(move |_| q.send(Command::PauseAll));
            let q = app.queue.clone();
            resume.connect_clicked(move |_| q.send(Command::ResumeAll));
        }
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.append(&speed);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        head.append(&spacer);
        controls.append(&pause);
        controls.append(&resume);
        head.append(&controls);
        body.append(&head);
        body.append(&bar);
        body.append(&status);
        tv.set_content(Some(&body));
        window.set_content(Some(&tv));

        // Drag & drop URLs onto the mini window too.
        window.add_controller(super::window::url_drop_target(app.clone()));
        {
            let app = app.clone();
            window.connect_close_request(move |_| {
                app.toggle_mini();
                glib::Propagation::Stop
            });
        }
        Self { window, speed, status, bar }
    }

    pub fn update(&self, speed: f64, active: usize, queued: usize, fraction: Option<f64>) {
        self.speed.set_text(&crate::util::format_speed(speed));
        self.status.set_text(&match (active, queued) {
            (0, 0) => "Idle".to_string(),
            (a, q) => format!("{a} active · {q} queued"),
        });
        match fraction {
            Some(f) => self.bar.set_fraction(f),
            None if active > 0 => self.bar.pulse(),
            None => self.bar.set_fraction(0.0),
        }
    }
}
