//! "Add download" dialog: HTTP, media (yt-dlp) and local transfer jobs.

use super::App;
use crate::ipc::IpcRequest;
use crate::media::ytdlp::MediaInfo;
use crate::model::*;
use crate::queue::Command;
use adw::prelude::*;
use chrono::{Local, NaiveDateTime, TimeZone, Utc};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

const MODES: [&str; 4] = ["Auto detect", "HTTP / HTTPS", "Media (yt-dlp)", "Local file copy"];
const AUDIO_FORMATS: [&str; 6] = ["mp3", "m4a", "opus", "flac", "wav", "best"];
const REMUX: [&str; 4] = ["Keep original", "mp4", "mkv", "webm"];
const SCHEDULE: [&str; 5] = ["Start now", "In 1 hour", "In 3 hours", "Tonight at 02:00", "Custom time"];

pub fn show(app: Rc<App>, prefill: Option<IpcRequest>) {
    let settings = app.settings.borrow().clone();
    let Some(win) = app.window.borrow().as_ref().map(|w| w.window.clone()) else { return };

    let dialog = adw::Dialog::builder().title("Add Download").content_width(600).content_height(720).build();
    let tv = adw::ToolbarView::new();
    let header = adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build();
    let cancel = gtk::Button::with_label("Cancel");
    let add = gtk::Button::with_label("Add");
    add.add_css_class("suggested-action");
    header.pack_start(&cancel);
    header.pack_end(&add);
    tv.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(12);
    content.set_margin_bottom(24);
    content.set_margin_start(16);
    content.set_margin_end(16);

    // ---- Source -------------------------------------------------------------
    let g_source = adw::PreferencesGroup::builder().title("Source").build();
    let url = adw::EntryRow::builder().title("URL or path (space separated for multiple)").build();
    let mode = adw::ComboRow::builder().title("Mode").model(&gtk::StringList::new(&MODES)).build();
    let dest_dir: Rc<RefCell<PathBuf>> = Rc::new(RefCell::new(settings.download_dir.clone()));
    let dest = adw::ActionRow::builder().title("Destination").subtitle(settings.download_dir.to_string_lossy().as_ref()).build();
    let pick = gtk::Button::from_icon_name("folder-open-symbolic");
    pick.add_css_class("flat");
    pick.set_valign(gtk::Align::Center);
    dest.add_suffix(&pick);
    dest.set_activatable_widget(Some(&pick));
    let filename = adw::EntryRow::builder().title("Filename (optional, auto-detected)").build();
    g_source.add(&url);
    g_source.add(&mode);
    g_source.add(&dest);
    g_source.add(&filename);
    content.append(&g_source);

    // ---- Media ----------------------------------------------------------------
    let g_media = adw::PreferencesGroup::builder().title("Media").description("Powered by yt-dlp and ffmpeg").visible(false).build();
    let probe_btn = gtk::Button::with_label("Fetch info");
    probe_btn.add_css_class("flat");
    probe_btn.set_valign(gtk::Align::Center);
    g_media.set_header_suffix(Some(&probe_btn));
    let info_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    info_box.set_visible(false);
    info_box.set_margin_bottom(8);
    let thumb = gtk::Picture::builder().width_request(160).height_request(90).content_fit(gtk::ContentFit::Cover).build();
    thumb.add_css_class("ft-thumb");
    let info_text = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info_text.set_valign(gtk::Align::Center);
    let info_title = gtk::Label::builder().xalign(0.0).wrap(true).build();
    info_title.add_css_class("ft-title");
    let info_sub = gtk::Label::builder().xalign(0.0).wrap(true).build();
    info_sub.add_css_class("ft-meta");
    info_text.append(&info_title);
    info_text.append(&info_sub);
    info_box.append(&thumb);
    info_box.append(&info_text);
    let media_list = gtk::ListBox::new();
    media_list.add_css_class("boxed-list");
    media_list.set_selection_mode(gtk::SelectionMode::None);
    let format = adw::ComboRow::builder().title("Format").subtitle(&settings.media.format).model(&gtk::StringList::new(&["Best available (auto)"])).build();
    let audio_only = adw::SwitchRow::builder().title("Audio only").subtitle("Extract audio with ffmpeg").build();
    let audio_fmt = adw::ComboRow::builder().title("Audio format").model(&gtk::StringList::new(&AUDIO_FORMATS)).build();
    audio_fmt.set_selected(AUDIO_FORMATS.iter().position(|f| *f == settings.media.audio_format).unwrap_or(0) as u32);
    let subs = adw::EntryRow::builder().title("Subtitle languages (e.g. en,de — empty = none)").build();
    let embed_subs = adw::SwitchRow::builder().title("Embed subtitles").build();
    let embed_thumb = adw::SwitchRow::builder().title("Embed thumbnail").build();
    let playlist = adw::SwitchRow::builder().title("Whole playlist / channel").visible(false).build();
    let template = adw::EntryRow::builder().title("Output template").text(&settings.media.output_template).build();
    let remux = adw::ComboRow::builder().title("Remux container").model(&gtk::StringList::new(&REMUX)).build();
    remux.set_selected(REMUX.iter().position(|r| *r == settings.media.remux_to).unwrap_or(0) as u32);
    for r in [format.upcast_ref::<gtk::Widget>(), audio_only.upcast_ref(), audio_fmt.upcast_ref(), subs.upcast_ref(), embed_subs.upcast_ref(), embed_thumb.upcast_ref(), playlist.upcast_ref(), template.upcast_ref(), remux.upcast_ref()] {
        media_list.append(r);
    }
    let media_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    media_box.append(&info_box);
    media_box.append(&media_list);
    g_media.add(&media_box);
    content.append(&g_media);

    // ---- Options ----------------------------------------------------------------
    let g_opts = adw::PreferencesGroup::builder().title("Options").build();
    let priority = adw::ComboRow::builder().title("Priority").model(&gtk::StringList::new(&["Low", "Normal", "High", "Urgent"])).selected(1).build();
    let segments = adw::SpinRow::with_range(1.0, 16.0, 1.0);
    segments.set_title("Segments (connections)");
    segments.set_value(settings.default_segments as f64);
    let limit = adw::SpinRow::with_range(0.0, 1_000_000.0, 64.0);
    limit.set_title("Speed limit (KiB/s, 0 = unlimited)");
    let checksum = adw::EntryRow::builder().title("Expected checksum (sha256/sha1/md5, optional)").build();
    let schedule = adw::ComboRow::builder().title("Schedule").model(&gtk::StringList::new(&SCHEDULE)).build();
    let custom_time = adw::EntryRow::builder().title("Custom start (YYYY-MM-DD HH:MM)").visible(false).build();
    let start_paused = adw::SwitchRow::builder().title("Add paused").build();
    for r in [priority.upcast_ref::<gtk::Widget>(), segments.upcast_ref(), limit.upcast_ref(), checksum.upcast_ref(), schedule.upcast_ref(), custom_time.upcast_ref(), start_paused.upcast_ref()] {
        g_opts.add(r);
    }
    content.append(&g_opts);

    // ---- Network & auth ----------------------------------------------------------
    let g_net = adw::PreferencesGroup::builder().title("Network & authentication").build();
    let exp = adw::ExpanderRow::builder().title("Per-download overrides").subtitle("Proxy, credentials, headers").build();
    let proxy = adw::EntryRow::builder().title("Proxy (http://… or socks5h://…)").build();
    let user = adw::EntryRow::builder().title("Username").build();
    let pass = adw::PasswordEntryRow::builder().title("Password").build();
    let referrer = adw::EntryRow::builder().title("Referrer").build();
    let cookie = adw::EntryRow::builder().title("Cookie header").build();
    let extra_header = adw::EntryRow::builder().title("Extra header (Name: value)").build();
    for r in [proxy.upcast_ref::<gtk::Widget>(), user.upcast_ref(), pass.upcast_ref(), referrer.upcast_ref(), cookie.upcast_ref(), extra_header.upcast_ref()] {
        exp.add_row(r);
    }
    g_net.add(&exp);
    content.append(&g_net);

    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&content).build();
    tv.set_content(Some(&scroller));
    dialog.set_child(Some(&tv));

    // ---- behaviour ------------------------------------------------------------------
    let media_info: Rc<RefCell<Option<MediaInfo>>> = Rc::new(RefCell::new(None));

    // Mode visibility
    {
        let g_media = g_media.clone();
        let url_c = url.clone();
        let dest_dir = dest_dir.clone();
        let dest = dest.clone();
        let media_dir = settings.media_dir.clone();
        let dl_dir = settings.download_dir.clone();
        let segments = segments.clone();
        let refresh = Rc::new(move |mode_idx: u32| {
            let is_media = mode_idx == 2 || (mode_idx == 0 && crate::util::is_probably_media_url(&url_c.text()));
            g_media.set_visible(is_media);
            segments.set_sensitive(!is_media && mode_idx != 3);
            let target = if is_media { &media_dir } else { &dl_dir };
            // only switch dir if user hasn't picked one manually
            if dest_dir.borrow().as_path() == dl_dir.as_path() || dest_dir.borrow().as_path() == media_dir.as_path() {
                *dest_dir.borrow_mut() = target.clone();
                dest.set_subtitle(&target.to_string_lossy());
            }
        });
        let r = refresh.clone();
        let m = mode.clone();
        url.connect_changed(move |_| r(m.selected()));
        let r = refresh.clone();
        mode.connect_selected_notify(move |m| r(m.selected()));
    }
    {
        let ct = custom_time.clone();
        schedule.connect_selected_notify(move |s| ct.set_visible(s.selected() == 4));
    }
    {
        let af = audio_fmt.clone();
        let fm = format.clone();
        audio_only.connect_active_notify(move |s| {
            af.set_sensitive(s.is_active());
            fm.set_sensitive(!s.is_active());
        });
    }
    {
        let dest_dir = dest_dir.clone();
        let dest = dest.clone();
        let win = win.clone();
        pick.connect_clicked(move |_| {
            let fd = gtk::FileDialog::builder().title("Choose destination").modal(true).build();
            let dest_dir = dest_dir.clone();
            let dest = dest.clone();
            fd.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                if let Ok(f) = res {
                    if let Some(p) = f.path() {
                        dest.set_subtitle(&p.to_string_lossy());
                        *dest_dir.borrow_mut() = p;
                    }
                }
            });
        });
    }
    // Probe media
    {
        let app = app.clone();
        let url = url.clone();
        let proxy = proxy.clone();
        let format = format.clone();
        let playlist = playlist.clone();
        let subs = subs.clone();
        let info_box = info_box.clone();
        let info_title = info_title.clone();
        let info_sub = info_sub.clone();
        let thumb = thumb.clone();
        let media_info = media_info.clone();
        let probe_btn2 = probe_btn.clone();
        probe_btn.connect_clicked(move |b| {
            let u = url.text().trim().to_string();
            if u.is_empty() {
                return;
            }
            b.set_sensitive(false);
            b.set_label("Fetching…");
            let (tx, rx) = tokio::sync::oneshot::channel();
            let p = proxy.text().trim().to_string();
            app.queue.send(Command::ProbeMedia { url: u, proxy: (!p.is_empty()).then_some(p), reply: tx });
            let (format, playlist, subs, info_box, info_title, info_sub, thumb, media_info, btn, app) =
                (format.clone(), playlist.clone(), subs.clone(), info_box.clone(), info_title.clone(), info_sub.clone(), thumb.clone(), media_info.clone(), probe_btn2.clone(), app.clone());
            glib::spawn_future_local(async move {
                btn.set_sensitive(true);
                btn.set_label("Fetch info");
                match rx.await {
                    Ok(Ok(info)) => {
                        info_title.set_text(&info.title);
                        let mut sub = vec![];
                        if let Some(u) = &info.uploader {
                            sub.push(u.clone());
                        }
                        if let Some(d) = info.duration {
                            sub.push(crate::util::format_duration(d as u64));
                        }
                        if info.is_playlist {
                            sub.push(format!("{} items", info.entry_count));
                        }
                        if !info.subtitles.is_empty() {
                            sub.push(format!("subs: {}", info.subtitles.join(",")));
                        }
                        info_sub.set_text(&sub.join(" · "));
                        info_box.set_visible(true);
                        playlist.set_visible(info.is_playlist);
                        playlist.set_active(info.is_playlist);
                        if !info.subtitles.is_empty() && subs.text().is_empty() {
                            subs.set_text(&info.subtitles.iter().take(2).cloned().collect::<Vec<_>>().join(","));
                        }
                        let mut labels: Vec<String> = vec!["Best available (auto)".into()];
                        labels.extend(info.formats.iter().map(|f| f.label()));
                        let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                        format.set_model(Some(&gtk::StringList::new(&refs)));
                        if let Some(t) = info.thumbnail.clone() {
                            let thumb = thumb.clone();
                            glib::spawn_future_local(async move {
                                if let Ok((bytes, _)) = gio::File::for_uri(&t).load_contents_future().await {
                                    if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from(&bytes[..])) {
                                        thumb.set_paintable(Some(&tex));
                                    }
                                }
                            });
                        }
                        *media_info.borrow_mut() = Some(info);
                    }
                    Ok(Err(e)) => app.toast(&format!("yt-dlp: {e}")),
                    Err(_) => app.toast("Probe cancelled"),
                }
            });
        });
    }

    // Prefill from IPC / clipboard
    if let Some(req) = prefill {
        if let Some(u) = &req.url {
            url.set_text(u);
        }
        if let Some(f) = &req.filename {
            filename.set_text(f);
        }
        if let Some(d) = &req.dir {
            dest.set_subtitle(d);
            *dest_dir.borrow_mut() = PathBuf::from(d);
        }
        if let Some(r) = &req.referrer {
            referrer.set_text(r);
        }
        if let Some(c) = &req.cookies {
            cookie.set_text(c);
        }
        if let Some(c) = &req.checksum {
            checksum.set_text(c);
        }
        if let Some(p) = &req.proxy {
            proxy.set_text(p);
        }
        match req.mode.as_deref() {
            Some("http") => mode.set_selected(1),
            Some("media") => mode.set_selected(2),
            Some("local") => mode.set_selected(3),
            _ => {}
        }
    }

    {
        let d = dialog.clone();
        cancel.connect_clicked(move |_| {
            d.close();
        });
    }
    {
        let dialog = dialog.clone();
        let app = app.clone();
        let url_for_add = url.clone();
        add.connect_clicked(move |_| {
            let raw = url_for_add.text().to_string();
            let sources: Vec<String> = raw.split_whitespace().map(|s| s.to_string()).filter(|s| !s.is_empty()).collect();
            if sources.is_empty() {
                app.toast("Enter at least one URL");
                return;
            }
            let scheduled_at = match schedule.selected() {
                0 => None,
                1 => Some(Utc::now() + chrono::Duration::hours(1)),
                2 => Some(Utc::now() + chrono::Duration::hours(3)),
                3 => {
                    let now = Local::now();
                    let mut t = now.date_naive().and_hms_opt(2, 0, 0).unwrap();
                    if t <= now.naive_local() {
                        t += chrono::Duration::days(1);
                    }
                    Local.from_local_datetime(&t).single().map(|d| d.with_timezone(&Utc))
                }
                _ => match NaiveDateTime::parse_from_str(custom_time.text().trim(), "%Y-%m-%d %H:%M") {
                    Ok(t) => Local.from_local_datetime(&t).single().map(|d| d.with_timezone(&Utc)),
                    Err(_) => {
                        app.toast("Invalid custom time, use YYYY-MM-DD HH:MM");
                        return;
                    }
                },
            };
            let checksum_v = crate::checksum::parse_user_checksum(&checksum.text());
            if !checksum.text().trim().is_empty() && checksum_v.is_none() {
                app.toast("Unrecognised checksum format");
                return;
            }
            let info = media_info.borrow().clone();
            let settings = app.settings.borrow().clone();
            let mut count = 0;
            for src in sources {
                let kind = match mode.selected() {
                    1 => JobKind::Http,
                    2 => JobKind::Media,
                    3 => JobKind::LocalTransfer,
                    _ => {
                        if crate::engine::local::is_local_source(&src) {
                            JobKind::LocalTransfer
                        } else if crate::util::is_probably_media_url(&src) {
                            JobKind::Media
                        } else {
                            JobKind::Http
                        }
                    }
                };
                if kind != JobKind::LocalTransfer && !crate::util::looks_like_url(&src) {
                    app.toast(&format!("Not a valid URL: {src}"));
                    continue;
                }
                let mut job = Job::new(kind, src.clone(), dest_dir.borrow().clone());
                let fname = filename.text().trim().to_string();
                if !fname.is_empty() {
                    job.filename = Some(crate::util::sanitize_filename(&fname));
                }
                job.priority = Priority::from_index(priority.selected());
                job.segments = segments.value() as u8;
                job.max_retries = settings.max_retries;
                let l = limit.value() as u64 * 1024;
                job.speed_limit = (l > 0).then_some(l);
                job.checksum = checksum_v.clone();
                job.scheduled_at = scheduled_at;
                let p = proxy.text().trim().to_string();
                job.proxy = (!p.is_empty()).then_some(p);
                let mut auth = Auth::default();
                auth.username = user.text().to_string();
                auth.password = pass.text().to_string();
                let r = referrer.text().trim().to_string();
                auth.referrer = (!r.is_empty()).then_some(r);
                let c = cookie.text().trim().to_string();
                if !c.is_empty() {
                    auth.headers.push(("Cookie".into(), c));
                }
                if let Some((k, v)) = extra_header.text().split_once(':') {
                    auth.headers.push((k.trim().into(), v.trim().into()));
                }
                if !auth.username.is_empty() || !auth.headers.is_empty() || auth.referrer.is_some() {
                    job.auth = Some(auth);
                }
                if kind == JobKind::Media {
                    let sel = format.selected() as usize;
                    let fmt = match (&info, sel) {
                        (Some(i), n) if n > 0 && n - 1 < i.formats.len() => {
                            let f = &i.formats[n - 1];
                            if f.is_video_only() { format!("{}+bestaudio/best", f.format_id) } else { f.format_id.clone() }
                        }
                        _ => settings.media.format.clone(),
                    };
                    let af = AUDIO_FORMATS[audio_fmt.selected() as usize];
                    let langs: Vec<String> = subs.text().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                    let tpl = template.text().trim().to_string();
                    job.media = Some(MediaOptions {
                        format: fmt,
                        audio_only: audio_only.is_active(),
                        audio_format: (af != "best").then(|| af.to_string()),
                        subtitles: langs,
                        embed_subtitles: embed_subs.is_active(),
                        embed_thumbnail: embed_thumb.is_active(),
                        playlist: playlist.is_active(),
                        output_template: if tpl.is_empty() { settings.media.output_template.clone() } else { tpl },
                        remux_to: match remux.selected() { 0 => None, i => Some(REMUX[i as usize].to_string()) },
                        extra_args: vec![],
                    });
                    if let Some(i) = &info {
                        if job.filename.is_none() && !i.title.is_empty() {
                            job.filename = Some(crate::util::sanitize_filename(&i.title));
                        }
                    }
                }
                if start_paused.is_active() {
                    job.state = JobState::Paused;
                }
                app.queue.send(Command::Add(job));
                count += 1;
            }
            if count > 0 {
                dialog.close();
            }
        });
    }

    dialog.present(Some(&win));
    url.grab_focus();
}
