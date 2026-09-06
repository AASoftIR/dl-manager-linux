//! StatusNotifierItem tray icon (KDE, GNOME with AppIndicator, most panels).
//! Runs on its own thread via `ksni`; talks to the UI through a channel.

#[derive(Debug, Clone, Copy)]
pub enum TrayMsg {
    ToggleWindow,
    ShowWindow,
    AddDownload,
    PauseAll,
    ResumeAll,
    Quit,
}

#[cfg(feature = "tray")]
mod imp {
    use super::TrayMsg;
    use ksni::menu::{MenuItem, StandardItem};

    pub struct FtTray {
        pub tx: async_channel::Sender<TrayMsg>,
        pub status_line: String,
    }

    impl ksni::Tray for FtTray {
        fn id(&self) -> String {
            "flowtransfer".into()
        }
        fn title(&self) -> String {
            "FlowTransfer".into()
        }
        fn icon_name(&self) -> String {
            "io.github.flowtransfer.FlowTransfer".into()
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: "FlowTransfer".into(), description: self.status_line.clone(), ..Default::default() }
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send_blocking(TrayMsg::ToggleWindow);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let send = |m: TrayMsg| move |t: &mut Self| { let _ = t.tx.send_blocking(m); };
            vec![
                StandardItem { label: self.status_line.clone(), enabled: false, ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: "Show FlowTransfer".into(), icon_name: "view-restore-symbolic".into(), activate: Box::new(send(TrayMsg::ShowWindow)), ..Default::default() }.into(),
                StandardItem { label: "Add download…".into(), icon_name: "list-add-symbolic".into(), activate: Box::new(send(TrayMsg::AddDownload)), ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: "Pause all".into(), icon_name: "media-playback-pause-symbolic".into(), activate: Box::new(send(TrayMsg::PauseAll)), ..Default::default() }.into(),
                StandardItem { label: "Resume all".into(), icon_name: "media-playback-start-symbolic".into(), activate: Box::new(send(TrayMsg::ResumeAll)), ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: "Quit".into(), icon_name: "application-exit-symbolic".into(), activate: Box::new(send(TrayMsg::Quit)), ..Default::default() }.into(),
            ]
        }
    }

    pub struct TrayHandle(ksni::Handle<FtTray>);

    impl TrayHandle {
        pub fn set_status(&self, line: String) {
            self.0.update(|t| t.status_line = line);
        }
        pub fn shutdown(&self) {
            self.0.shutdown();
        }
    }

    pub fn start(tx: async_channel::Sender<TrayMsg>) -> Option<TrayHandle> {
        let service = ksni::TrayService::new(FtTray { tx, status_line: "Idle".into() });
        let handle = service.handle();
        service.spawn();
        Some(TrayHandle(handle))
    }
}

#[cfg(not(feature = "tray"))]
mod imp {
    use super::TrayMsg;
    pub struct TrayHandle;
    impl TrayHandle {
        pub fn set_status(&self, _line: String) {}
        pub fn shutdown(&self) {}
    }
    pub fn start(_tx: async_channel::Sender<TrayMsg>) -> Option<TrayHandle> {
        None
    }
}

pub use imp::{start, TrayHandle};
