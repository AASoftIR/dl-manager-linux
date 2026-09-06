//! FlowTransfer — high-performance download & transfer manager for Linux.

use flowtransfer::{config, ipc, queue, ui};
use std::process::ExitCode;

const HELP: &str = "\
FlowTransfer — download & transfer manager

USAGE:
    flowtransfer [URL|PATH|flowtransfer://...]...   open the app and add downloads
    flowtransfer --send <URL> [--filename NAME]       add to a running instance (no window)
    flowtransfer --native-messaging                   browser native-messaging host mode
    flowtransfer --version | --help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("flowtransfer {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--native-messaging") {
        return match ipc::native_messaging_loop() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("native messaging: {e:#}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(pos) = args.iter().position(|a| a == "--send") {
        let Some(url) = args.get(pos + 1) else {
            eprintln!("--send requires a URL");
            return ExitCode::FAILURE;
        };
        let mut req = ipc::request_from_arg(url).unwrap_or(ipc::IpcRequest { action: "add".into(), url: Some(url.clone()), ..Default::default() });
        if let Some(p) = args.iter().position(|a| a == "--filename") {
            req.filename = args.get(p + 1).cloned();
        }
        return match ipc::send(&req) {
            Ok(r) if r.ok => {
                println!("{}", r.id.unwrap_or_else(|| "ok".into()));
                ExitCode::SUCCESS
            }
            Ok(r) => {
                eprintln!("error: {}", r.error.unwrap_or_default());
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::FAILURE
            }
        };
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "flowtransfer=info,warn".into()))
        .with_writer(std::io::stderr)
        .init();

    let settings = config::Settings::load();
    let db_path = config::data_dir().join("flowtransfer.db");
    let (queue, events) = queue::spawn(settings.clone(), db_path);

    let ipc_rx = if settings.ipc_enabled {
        let (tx, rx) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("flowtransfer-ipc".into())
            .spawn(move || {
                if let Err(e) = ipc::serve(tx) {
                    tracing::info!("IPC server not started: {e}");
                }
            })
            .expect("spawn ipc thread");
        Some(rx)
    } else {
        None
    };

    // Strip our own flags before handing the argument vector to GApplication.
    let gtk_args: Vec<String> = args.into_iter().filter(|a| a != "--start-minimized").collect();
    let code = ui::run(settings, queue, events, ipc_rx, gtk_args);
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code.clamp(0, 255) as u8)
    }
}
