//! Preferences dialog. Every change is saved immediately and pushed to the queue.

use super::App;
use crate::config::*;
use adw::prelude::*;
use chrono::NaiveTime;
use std::rc::Rc;

fn apply(app: &Rc<App>, f: impl FnOnce(&mut Settings)) {
    let mut s = app.settings.borrow_mut();
    f(&mut s);
    if let Err(e) = s.save() {
        tracing::warn!("save settings: {e}");
    }
    app.queue.send(crate::queue::Command::UpdateSettings(s.clone()));
    let theme = s.theme;
    drop(s);
    super::apply_theme(theme);
}

fn spin(title: &str, subtitle: &str, min: f64, max: f64, step: f64, value: f64) -> adw::SpinRow {
    let r = adw::SpinRow::with_range(min, max, step);
    r.set_title(title);
    r.set_subtitle(subtitle);
    r.set_value(value);
    r
}

fn folder_row(app: &Rc<App>, title: &str, current: &std::path::Path, on_pick: impl Fn(&Rc<App>, std::path::PathBuf) + 'static) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).subtitle(current.to_string_lossy().as_ref()).build();
    let btn = gtk::Button::from_icon_name("folder-open-symbolic");
    btn.add_css_class("flat");
    btn.set_valign(gtk::Align::Center);
    row.add_suffix(&btn);
    row.set_activatable_widget(Some(&btn));
    let app = app.clone();
    let row_c = row.clone();
    let on_pick = Rc::new(on_pick);
    btn.connect_clicked(move |b| {
        let fd = gtk::FileDialog::builder().modal(true).build();
        let win = b.root().and_downcast::<gtk::Window>();
        let app = app.clone();
        let row_c = row_c.clone();
        let on_pick = on_pick.clone();
        fd.select_folder(win.as_ref(), gio::Cancellable::NONE, move |res| {
            if let Ok(f) = res {
                if let Some(p) = f.path() {
                    row_c.set_subtitle(&p.to_string_lossy());
                    on_pick(&app, p);
                }
            }
        });
    });
    row
}

pub fn show(app: Rc<App>) {
    let s = app.settings.borrow().clone();
    let dialog = adw::PreferencesDialog::builder().title("Preferences").content_width(640).build();

    // ================= General =================
    let general = adw::PreferencesPage::builder().title("General").icon_name("preferences-system-symbolic").build();
    let g = adw::PreferencesGroup::builder().title("Locations").build();
    g.add(&folder_row(&app, "Download folder", &s.download_dir, |a, p| apply(a, |s| s.download_dir = p)));
    g.add(&folder_row(&app, "Media folder", &s.media_dir, |a, p| apply(a, |s| s.media_dir = p)));
    general.add(&g);

    let g = adw::PreferencesGroup::builder().title("Transfers").build();
    let r = spin("Concurrent downloads", "Jobs running at the same time", 1.0, 16.0, 1.0, s.max_concurrent as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.max_concurrent = r.value() as usize)); }
    g.add(&r);
    let r = spin("Segments per download", "Parallel connections for range-capable servers", 1.0, 16.0, 1.0, s.default_segments as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.default_segments = r.value() as u8)); }
    g.add(&r);
    let r = spin("Minimum size for segmenting (MiB)", "Smaller files use a single connection", 1.0, 4096.0, 1.0, (s.segment_min_size / 1024 / 1024) as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.segment_min_size = r.value() as u64 * 1024 * 1024)); }
    g.add(&r);
    let r = spin("Retries", "Automatic retry attempts per job", 0.0, 50.0, 1.0, s.max_retries as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.max_retries = r.value() as u32)); }
    g.add(&r);
    let r = spin("Retry delay (s)", "Multiplied by the attempt number", 1.0, 600.0, 1.0, s.retry_delay_secs as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.retry_delay_secs = r.value() as u64)); }
    g.add(&r);
    let r = adw::SwitchRow::builder().title("Ask before replacing files").subtitle("Also warns about repeated URLs").active(s.ask_before_replace).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.ask_before_replace = r.is_active())); }
    g.add(&r);
    general.add(&g);

    let g = adw::PreferencesGroup::builder().title("Appearance & behaviour").build();
    let r = adw::ComboRow::builder().title("Theme").model(&gtk::StringList::new(&["Follow system", "Light", "Dark"])).build();
    r.set_selected(match s.theme { Theme::System => 0, Theme::Light => 1, Theme::Dark => 2 });
    { let a = app.clone(); r.connect_selected_notify(move |r| apply(&a, |s| s.theme = match r.selected() { 1 => Theme::Light, 2 => Theme::Dark, _ => Theme::System })); }
    g.add(&r);
    let r = adw::ComboRow::builder().title("Queue layout").model(&gtk::StringList::new(&["Cards", "Compact list"])).build();
    r.set_selected(match s.layout { Layout::Cards => 0, Layout::Compact => 1 });
    { let a = app.clone(); r.connect_selected_notify(move |r| { let l = if r.selected() == 1 { Layout::Compact } else { Layout::Cards }; apply(&a, |s| s.layout = l); a.set_layout(l); }); }
    g.add(&r);
    let r = adw::SwitchRow::builder().title("Show tray icon").subtitle("StatusNotifier icon; closing the window keeps FlowTransfer running").active(s.show_tray_icon).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.show_tray_icon = r.is_active())); }
    g.add(&r);
    let r = adw::SwitchRow::builder().title("Desktop notifications").active(s.notify_on_complete).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.notify_on_complete = r.is_active())); }
    g.add(&r);
    let r = adw::SwitchRow::builder().title("Clipboard URL detection").subtitle("Off by default. Only reads the clipboard when the FlowTransfer window gains focus; nothing is sent anywhere.").active(s.clipboard_detection).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.clipboard_detection = r.is_active())); }
    g.add(&r);
    let r = spin("History auto-cleanup (days)", "0 keeps history forever", 0.0, 3650.0, 1.0, s.history_auto_cleanup_days as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.history_auto_cleanup_days = r.value() as u32)); }
    g.add(&r);
    general.add(&g);
    dialog.add(&general);

    // ================= Network =================
    let net = adw::PreferencesPage::builder().title("Network").icon_name("network-workgroup-symbolic").build();
    let g = adw::PreferencesGroup::builder().title("Proxy").description("Applies to HTTP downloads and yt-dlp. Individual downloads can override it.").build();
    let mode = adw::ComboRow::builder().title("Proxy type").model(&gtk::StringList::new(&["None (direct)", "HTTP / HTTPS proxy", "SOCKS5 proxy"])).build();
    mode.set_selected(match s.proxy.mode { ProxyMode::None => 0, ProxyMode::Http => 1, ProxyMode::Socks5 => 2 });
    { let a = app.clone(); mode.connect_selected_notify(move |r| apply(&a, |s| s.proxy.mode = match r.selected() { 1 => ProxyMode::Http, 2 => ProxyMode::Socks5, _ => ProxyMode::None })); }
    g.add(&mode);
    let r = adw::EntryRow::builder().title("Proxy URL (http://host:port or socks5h://host:port)").text(&s.proxy.url).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.proxy.url = r.text().trim().to_string())); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("Proxy username").text(&s.proxy.username).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.proxy.username = r.text().to_string())); }
    g.add(&r);
    let r = adw::PasswordEntryRow::builder().title("Proxy password").text(&s.proxy.password).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.proxy.password = r.text().to_string())); }
    g.add(&r);
    net.add(&g);
    let g = adw::PreferencesGroup::builder().title("Limits & timeouts").build();
    let r = spin("Global bandwidth limit (KiB/s)", "0 = unlimited; applied live to running downloads", 0.0, 10_000_000.0, 128.0, (s.global_speed_limit / 1024) as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.global_speed_limit = r.value() as u64 * 1024)); }
    g.add(&r);
    let r = spin("Connection timeout (s)", "", 3.0, 300.0, 1.0, s.connect_timeout_secs as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.connect_timeout_secs = r.value() as u64)); }
    g.add(&r);
    let r = spin("Read timeout (s)", "Stalled connections are retried after this", 5.0, 600.0, 1.0, s.read_timeout_secs as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.read_timeout_secs = r.value() as u64)); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("User agent").text(&s.user_agent).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.user_agent = r.text().to_string())); }
    g.add(&r);
    net.add(&g);
    dialog.add(&net);

    // ================= Scheduler =================
    let sched = adw::PreferencesPage::builder().title("Scheduler").icon_name("alarm-symbolic").build();
    let g = adw::PreferencesGroup::builder().title("Allowed time window").description("When enabled, downloads only run inside this window; running jobs pause outside it and resume automatically.").build();
    let w = s.allowed_windows.first().cloned().unwrap_or(TimeWindow { start: NaiveTime::from_hms_opt(23, 0, 0).unwrap(), end: NaiveTime::from_hms_opt(7, 0, 0).unwrap(), days: vec![], enabled: false });
    let ensure_window = |s: &mut Settings| {
        if s.allowed_windows.is_empty() {
            s.allowed_windows.push(TimeWindow { start: NaiveTime::from_hms_opt(23, 0, 0).unwrap(), end: NaiveTime::from_hms_opt(7, 0, 0).unwrap(), days: vec![], enabled: false });
        }
    };
    let r = adw::SwitchRow::builder().title("Restrict downloads to a time window").active(w.enabled).build();
    { let a = app.clone(); r.connect_active_notify(move |r| { let v = r.is_active(); apply(&a, |s| { ensure_window(s); s.allowed_windows[0].enabled = v; }); }); }
    g.add(&r);
    let start = adw::EntryRow::builder().title("Start (HH:MM)").text(&w.start.format("%H:%M").to_string()).build();
    { let a = app.clone(); start.connect_changed(move |r| { if let Ok(t) = NaiveTime::parse_from_str(r.text().trim(), "%H:%M") { apply(&a, |s| { ensure_window(s); s.allowed_windows[0].start = t; }); } }); }
    g.add(&start);
    let end = adw::EntryRow::builder().title("End (HH:MM)").text(&w.end.format("%H:%M").to_string()).build();
    { let a = app.clone(); end.connect_changed(move |r| { if let Ok(t) = NaiveTime::parse_from_str(r.text().trim(), "%H:%M") { apply(&a, |s| { ensure_window(s); s.allowed_windows[0].end = t; }); } }); }
    g.add(&end);
    let days_row = adw::ActionRow::builder().title("Days").subtitle("None selected = every day").build();
    let days_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    days_box.set_valign(gtk::Align::Center);
    for d in 1..=7u32 {
        let t = gtk::ToggleButton::with_label(Settings::weekday_name(d));
        t.add_css_class("flat");
        t.set_active(w.days.contains(&d));
        let a = app.clone();
        t.connect_toggled(move |t| { let on = t.is_active(); apply(&a, |s| { ensure_window(s); let days = &mut s.allowed_windows[0].days; days.retain(|x| *x != d); if on { days.push(d); days.sort(); } }); });
        days_box.append(&t);
    }
    days_row.add_suffix(&days_box);
    g.add(&days_row);
    sched.add(&g);

    let g = adw::PreferencesGroup::builder().title("After the queue completes").description("Dangerous: the chosen action is executed after a visible countdown that you can cancel.").build();
    let r = adw::SwitchRow::builder().title("Run an action when all downloads finish").active(s.shutdown.enabled).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.shutdown.enabled = r.is_active())); }
    g.add(&r);
    let r = adw::ComboRow::builder().title("Action").model(&gtk::StringList::new(&["Power off", "Suspend", "Hibernate", "Custom command"])).build();
    r.set_selected(match s.shutdown.action { ShutdownAction::PowerOff => 0, ShutdownAction::Suspend => 1, ShutdownAction::Hibernate => 2, ShutdownAction::Custom => 3 });
    { let a = app.clone(); r.connect_selected_notify(move |r| apply(&a, |s| s.shutdown.action = match r.selected() { 1 => ShutdownAction::Suspend, 2 => ShutdownAction::Hibernate, 3 => ShutdownAction::Custom, _ => ShutdownAction::PowerOff })); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("Custom command (run with sh -c)").text(&s.shutdown.custom_command).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.shutdown.custom_command = r.text().to_string())); }
    g.add(&r);
    let r = spin("Countdown before executing (s)", "", 5.0, 600.0, 5.0, s.shutdown.countdown_secs as f64);
    { let a = app.clone(); r.connect_value_notify(move |r| apply(&a, |s| s.shutdown.countdown_secs = r.value() as u32)); }
    g.add(&r);
    sched.add(&g);

    let g = adw::PreferencesGroup::builder().title("Recurring media checks").description("Explicitly opt-in: FlowTransfer periodically asks yt-dlp for new items on these URLs (channels, playlists) and downloads only what it has not seen before.").build();
    let add_btn = gtk::Button::from_icon_name("list-add-symbolic");
    add_btn.add_css_class("flat");
    g.set_header_suffix(Some(&add_btn));
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    fn recurring_row(app: &Rc<App>, rc: &RecurringCheck, list: &gtk::ListBox) -> adw::ExpanderRow {
        let id = rc.id;
        let title: String = if rc.url.is_empty() { "New check".to_string() } else { rc.url.clone() };
        let row = adw::ExpanderRow::builder().title(title).subtitle(format!("every {} min", rc.interval_minutes)).show_enable_switch(true).enable_expansion(rc.enabled).build();
        { let a = app.clone(); row.connect_enable_expansion_notify(move |r| { let v = r.enables_expansion(); apply(&a, |s| { if let Some(c) = s.recurring.iter_mut().find(|c| c.id == id) { c.enabled = v; } }); }); }
        let url = adw::EntryRow::builder().title("Channel / playlist URL").text(&rc.url).build();
        { let a = app.clone(); let row_c = row.clone(); url.connect_changed(move |e| { let v = e.text().trim().to_string(); row_c.set_title(&v); apply(&a, |s| { if let Some(c) = s.recurring.iter_mut().find(|c| c.id == id) { c.url = v; } }); }); }
        row.add_row(&url);
        let iv = spin("Interval (minutes)", "", 5.0, 10080.0, 5.0, rc.interval_minutes as f64);
        { let a = app.clone(); let row_c = row.clone(); iv.connect_value_notify(move |r| { let v = r.value() as u32; row_c.set_subtitle(&format!("every {v} min")); apply(&a, |s| { if let Some(c) = s.recurring.iter_mut().find(|c| c.id == id) { c.interval_minutes = v; } }); }); }
        row.add_row(&iv);
        let ao = adw::SwitchRow::builder().title("Audio only").active(rc.audio_only).build();
        { let a = app.clone(); ao.connect_active_notify(move |r| { let v = r.is_active(); apply(&a, |s| { if let Some(c) = s.recurring.iter_mut().find(|c| c.id == id) { c.audio_only = v; } }); }); }
        row.add_row(&ao);
        row.add_row(&folder_row(app, "Destination", &rc.destination, move |a, p| apply(a, |s| { if let Some(c) = s.recurring.iter_mut().find(|c| c.id == id) { c.destination = p; } })));
        let del = gtk::Button::with_label("Remove check");
        del.add_css_class("destructive-action");
        del.set_margin_top(6);
        del.set_margin_bottom(6);
        del.set_halign(gtk::Align::End);
        { let a = app.clone(); let list = list.clone(); let row_c = row.clone(); del.connect_clicked(move |_| { apply(&a, |s| s.recurring.retain(|c| c.id != id)); list.remove(&row_c); }); }
        let del_row = adw::ActionRow::new();
        del_row.add_suffix(&del);
        row.add_row(&del_row);
        row
    }
    for rc in &s.recurring {
        list.append(&recurring_row(&app, rc, &list));
    }
    { let a = app.clone(); let list = list.clone(); add_btn.connect_clicked(move |_| {
        let rc = RecurringCheck { id: uuid::Uuid::new_v4(), url: String::new(), interval_minutes: 60, enabled: false, audio_only: false, destination: a.settings.borrow().media_dir.clone(), last_run: None };
        apply(&a, |s| s.recurring.push(rc.clone()));
        let row = recurring_row(&a, &rc, &list);
        list.append(&row);
        row.set_expanded(true);
    }); }
    g.add(&list);
    sched.add(&g);
    dialog.add(&sched);

    // ================= Media =================
    let media = adw::PreferencesPage::builder().title("Media").icon_name("video-x-generic-symbolic").build();
    let g = adw::PreferencesGroup::builder().title("External tools").build();
    let yt = adw::EntryRow::builder().title("yt-dlp executable").text(&s.ytdlp_path).build();
    { let a = app.clone(); yt.connect_changed(move |r| apply(&a, |s| s.ytdlp_path = r.text().trim().to_string())); }
    g.add(&yt);
    let ff = adw::EntryRow::builder().title("ffmpeg executable").text(&s.ffmpeg_path).build();
    { let a = app.clone(); ff.connect_changed(move |r| apply(&a, |s| s.ffmpeg_path = r.text().trim().to_string())); }
    g.add(&ff);
    let versions = adw::ActionRow::builder().title("Detected versions").subtitle("checking…").build();
    g.add(&versions);
    {
        let v = versions.clone();
        let (yt_p, ff_p) = (s.ytdlp_path.clone(), s.ffmpeg_path.clone());
        let (tx, rx) = tokio::sync::oneshot::channel::<(Option<String>, Option<String>)>();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let r = rt.block_on(async { (crate::media::ytdlp::version(&yt_p).await, crate::media::ffmpeg::version(&ff_p).await) });
            let _ = tx.send(r);
        });
        glib::spawn_future_local(async move {
            if let Ok((y, f)) = rx.await {
                v.set_subtitle(&format!("yt-dlp: {} · ffmpeg: {}", y.unwrap_or_else(|| "not found".into()), f.unwrap_or_else(|| "not found".into())));
            }
        });
    }
    media.add(&g);
    let g = adw::PreferencesGroup::builder().title("Defaults").build();
    let r = adw::EntryRow::builder().title("Format selector").text(&s.media.format).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.media.format = r.text().trim().to_string())); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("Output template").text(&s.media.output_template).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.media.output_template = r.text().trim().to_string())); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("Audio format for extraction").text(&s.media.audio_format).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.media.audio_format = r.text().trim().to_string())); }
    g.add(&r);
    let r = adw::EntryRow::builder().title("Subtitle languages").text(&s.media.subtitle_langs).build();
    { let a = app.clone(); r.connect_changed(move |r| apply(&a, |s| s.media.subtitle_langs = r.text().trim().to_string())); }
    g.add(&r);
    media.add(&g);
    dialog.add(&media);

    // ================= Integration =================
    let integ = adw::PreferencesPage::builder().title("Integration").icon_name("web-browser-symbolic").build();
    let g = adw::PreferencesGroup::builder().title("Browser & scripts").description("Three ways to hand downloads to FlowTransfer. See docs/browser-integration.md.").build();
    let r = adw::SwitchRow::builder().title("Enable local socket API").subtitle("Restart required").active(s.ipc_enabled).build();
    { let a = app.clone(); r.connect_active_notify(move |r| apply(&a, |s| s.ipc_enabled = r.is_active())); }
    g.add(&r);
    g.add(&adw::ActionRow::builder().title("Socket path").subtitle(crate::ipc::socket_path().to_string_lossy().as_ref()).subtitle_selectable(true).build());
    g.add(&adw::ActionRow::builder().title("URL scheme").subtitle("flowtransfer://add?url=<encoded-url>&filename=<name>").subtitle_selectable(true).build());
    g.add(&adw::ActionRow::builder().title("Command line").subtitle("flowtransfer https://example.com/file.iso").subtitle_selectable(true).build());
    g.add(&adw::ActionRow::builder().title("Native messaging host").subtitle("flowtransfer --native-messaging  (see docs for the manifest)").subtitle_selectable(true).build());
    integ.add(&g);
    dialog.add(&integ);

    if let Some(w) = app.window.borrow().as_ref() {
        dialog.present(Some(&w.window));
    }
}
