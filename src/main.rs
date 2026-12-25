#![windows_subsystem = "windows"]

mod anki;
mod app;
mod atomic_file;
mod audio;
#[cfg(test)]
mod bench_v06;
mod config;
mod desktop;
mod diagnostics;
mod history;
mod http_body;
mod http_client;
mod keys;
mod langdetect;
mod languages;
mod markdown_fence;
mod naming;
mod ocr;
mod platform;
mod screen;
mod selection;
mod slash;
mod translate;
mod trigger;
mod ui;
mod updater;

fn parse_wait_pid() -> Option<u32> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--wait-pid" {
            return args.next().and_then(|v| v.parse::<u32>().ok());
        }
    }
    None
}

fn main() {
    diagnostics::install_panic_hook();
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--install-update")) {
        std::process::exit(updater::run_install_helper(args));
    }
    let wait_pid = parse_wait_pid();
    if let Some(prev_pid) = wait_pid
        && let Err(err) = platform::wait_for_process_exit(prev_pid, 30_000)
    {
        platform::show_error(&err);
        return;
    }
    let handoff_deadline = std::time::Instant::now() + std::time::Duration::from_millis(3_000);
    loop {
        match platform::ensure_single_instance() {
            Ok(true) => break,
            Err(err) => {
                platform::show_error(&err);
                return;
            }
            Ok(false) if wait_pid.is_some() && std::time::Instant::now() < handoff_deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(false) => {
                let open_settings = std::env::args().any(|arg| arg == "--settings");
                platform::signal_existing_instance(open_settings);
                return;
            }
        }
    }
    let (settings, settings_existed) = loop {
        match config::load_with_existed() {
            Ok(loaded) => break loaded,
            Err(err) => {
                use windows::Win32::UI::WindowsAndMessaging::{
                    IDRETRY, MB_ICONERROR, MB_RETRYCANCEL, MessageBoxW,
                };
                use windows::core::{HSTRING, w};
                let message = HSTRING::from(format!("{err}\n\n修复或解锁文件后可以重试。"));
                if unsafe {
                    MessageBoxW(
                        None,
                        &message,
                        w!("Glosyn · 无法加载配置"),
                        MB_RETRYCANCEL | MB_ICONERROR,
                    )
                } != IDRETRY
                {
                    return;
                }
            }
        }
    };
    desktop::run(settings, settings_existed);
}
