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
mod ipc;
mod keys;
mod langdetect;
mod languages;
mod markdown_fence;
mod naming;
mod ocr;
mod platform;
mod resident;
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

fn fallback_arguments(arguments: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    let mut fallback = vec![
        "--single-process".into(),
        "--wait-pid".into(),
        std::process::id().to_string().into(),
    ];
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        if argument == "--wait-pid" {
            remaining.next();
        } else {
            fallback.push(argument.clone());
        }
    }
    fallback
}

fn main() {
    diagnostics::install_panic_hook();
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--install-update")) {
        std::process::exit(updater::run_install_helper(args));
    }
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.iter().any(|arg| arg == "--ui-host") {
        let pipe_name = arguments
            .windows(2)
            .find(|pair| pair[0] == "--pipe")
            .and_then(|pair| pair[1].to_str())
            .map(str::to_owned);
        let Some(pipe_name) = pipe_name else {
            platform::show_error("UI 子进程缺少有效命名管道参数。");
            return;
        };
        let hidden = arguments
            .iter()
            .any(|arg| arg == "--hidden" || arg == "--prewarm" || arg == "--hidden-prewarm");
        let (settings, settings_existed) = match config::load_with_existed() {
            Ok(loaded) => loaded,
            Err(error) => {
                drop(ipc::connect(&pipe_name));
                platform::show_error(&error);
                return;
            }
        };
        if let Err(error) = desktop::run_ui_host(settings, settings_existed, &pipe_name, hidden) {
            platform::show_error(&error);
        }
        return;
    }
    let wait_pid = parse_wait_pid();
    if let Some(prev_pid) = wait_pid
        && let Err(err) = platform::wait_for_process_exit(prev_pid, 30_000)
    {
        platform::show_error(&err);
        return;
    }
    let startup = match updater::Startup::from_args(&arguments) {
        Ok(startup) => startup,
        Err(error) => {
            diagnostics::warn(
                diagnostics::Category::Updater,
                "invalid_handoff",
                serde_json::json!({ "error": error }),
            );
            return;
        }
    };
    let restarting = startup.is_restart();
    let handoff_deadline = std::time::Instant::now() + std::time::Duration::from_millis(3_000);
    let is_update_restart = arguments.iter().any(|arg| arg == "--updated-from")
        || arguments
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with("--updated-from="));
    loop {
        match platform::ensure_single_instance(restarting) {
            Ok(true) => break,
            _ if restarting => return,
            Err(err) => {
                platform::show_error(&err);
                return;
            }
            Ok(false)
                if wait_pid.is_some()
                    && is_update_restart
                    && std::time::Instant::now() < handoff_deadline =>
            {
                platform::signal_existing_restart_instance();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(false) if wait_pid.is_some() && std::time::Instant::now() < handoff_deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(false) => {
                if !arguments.iter().any(|arg| arg == "--hidden") {
                    platform::signal_existing_instance(
                        arguments.iter().any(|arg| arg == "--settings"),
                    );
                }
                return;
            }
        }
    }
    let (settings, settings_existed) = loop {
        match config::load_with_existed() {
            Ok(loaded) => break loaded,
            Err(_) if restarting => return,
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
    let single_process = arguments.iter().any(|arg| arg == "--single-process");
    if single_process {
        desktop::run(settings, settings_existed, startup);
    } else {
        let hidden = arguments.iter().any(|arg| arg == "--hidden");
        let open_settings = arguments.iter().any(|arg| arg == "--settings");
        if let Err(error) = resident::run(settings, open_settings, hidden, startup) {
            diagnostics::warn(
                diagnostics::Category::System,
                "resident_fallback",
                serde_json::json!({ "reason": error }),
            );
            if restarting {
                return;
            }
            let restart = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .args(fallback_arguments(&arguments))
                    .spawn()
            });
            if let Err(restart_error) = restart {
                platform::show_error(&format!(
                    "常驻进程不可用：{error}\n无法启动单进程模式：{restart_error}"
                ));
            }
        }
    }
}

#[test]
fn resident_fallback_preserves_launch_intent_and_waits_for_the_right_process() {
    let input = ["--wait-pid", "11", "--settings", "--updated-from", "0.7.1"];
    let arguments = fallback_arguments(&input.map(std::ffi::OsString::from));
    assert_eq!(arguments[0], "--single-process");
    assert_eq!(arguments[1], "--wait-pid");
    assert_eq!(arguments[2], std::process::id().to_string().as_str());
    assert_eq!(arguments[3..], ["--settings", "--updated-from", "0.7.1"]);
    assert_eq!(fallback_arguments(&["--hidden".into()])[3], "--hidden");
}
