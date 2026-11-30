#![windows_subsystem = "windows"]

mod app;
mod audio;
mod config;
mod history;
mod keys;
mod langdetect;
mod languages;
mod naming;
mod ocr;
mod platform;
mod screen;
mod selection;
mod theme;
mod translate;
mod trigger;
mod ui;
mod updater;

use app::GlosynApp;

fn load_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("embedded icon")
        .to_rgba8();
    let (width, height) = image.dimensions();
    egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    }
}

fn parse_wait_pid() -> Option<u32> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--wait-pid" {
            return args.next().and_then(|v| v.parse::<u32>().ok());
        }
    }
    None
}

fn main() -> eframe::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--install-update")) {
        std::process::exit(updater::run_install_helper(args));
    }
    if let Some(prev_pid) = parse_wait_pid() {
        platform::wait_for_process_exit(prev_pid, windows::Win32::System::Threading::INFINITE);
    }
    if !platform::ensure_single_instance() {
        let open_settings = std::env::args().any(|arg| arg == "--settings");
        platform::signal_existing_instance(open_settings);
        return Ok(());
    }
    updater::cleanup_old_binary();
    let settings = loop {
        match config::load() {
            Ok(settings) => break settings,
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
                    return Ok(());
                }
            }
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Glosyn")
            .with_inner_size([480.0, 420.0])
            .with_min_inner_size([1.0, 1.0])
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_transparent(true)
            // Start visible even for --hidden: eframe on Windows can stop
            // processing tray/hotkey events while its viewport has never been
            // shown. The first frame immediately parks the window off-screen.
            .with_visible(true)
            .with_icon(load_icon()),
        multisampling: 0,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Glosyn",
        options,
        Box::new(move |cc| Ok(Box::new(GlosynApp::new(cc, settings)))),
    )
}
