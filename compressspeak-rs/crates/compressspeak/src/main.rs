#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod player;
mod settings;
mod symphonia_source;
mod theme;
mod widgets;

use app::CompressSpeakApp;
use cs_core::APP_NAME;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

fn main() -> eframe::Result<()> {
    let verbose = wants_verbose();
    if verbose {
        attach_console();
    }

    install_panic_hook();
    init_logging(verbose);

    if verbose {
        eprintln!(
            "Compress Speak verbose\n  log   : {}\n  panic : {}",
            verbose_log_path().display(),
            panic_log_path().display()
        );
        tracing::info!("mode verbose actif (--verbose / COMPRESSSPEAK_VERBOSE=1)");
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([800.0, 500.0])
            .with_title(APP_NAME),
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        native_options,
        Box::new(|cc| Ok(Box::new(CompressSpeakApp::new(cc)))),
    )
}

fn wants_verbose() -> bool {
    if std::env::args().any(|a| a == "--verbose" || a == "-v") {
        return true;
    }
    matches!(
        std::env::var("COMPRESSSPEAK_VERBOSE").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes") | Ok("YES")
    )
}

fn panic_log_path() -> PathBuf {
    cs_core::data_dir().join("panic.log")
}

fn verbose_log_path() -> PathBuf {
    cs_core::data_dir().join("compressspeak.log")
}

fn init_logging(verbose: bool) {
    let filter = if verbose {
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            "debug,wgpu_core=warn,wgpu_hal=warn,naga=warn,egui_wgpu=warn".into()
        })
    } else {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "info".into())
    };

    if verbose {
        if let Some(parent) = verbose_log_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::File::create(verbose_log_path()) {
            Ok(file) => {
                tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_writer(Mutex::new(file))
                    .with_ansi(false)
                    .init();
                return;
            }
            Err(e) => {
                eprintln!("impossible d'ouvrir compressspeak.log: {e}");
            }
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "box payload".into()
        };
        let msg = format!(
            "PANIC at {location}\n{payload}\nbacktrace:\n{}",
            std::backtrace::Backtrace::force_capture()
        );
        let _ = writeln!(std::io::stderr(), "{msg}");
        if let Some(parent) = panic_log_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(panic_log_path(), &msg);
        default_hook(info);
    }));
}

#[cfg(windows)]
fn attach_console() {
    unsafe {
        type BOOL = i32;
        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(dw_process_id: u32) -> BOOL;
            fn AllocConsole() -> BOOL;
            fn SetConsoleTitleW(lp_console_title: *const u16) -> BOOL;
            fn SetConsoleOutputCP(w_code_page_id: u32) -> BOOL;
        }
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            let _ = AllocConsole();
        }
        let _ = SetConsoleOutputCP(65001);
        let title: Vec<u16> = "Compress Speak — verbose\0".encode_utf16().collect();
        let _ = SetConsoleTitleW(title.as_ptr());
    }
}

#[cfg(not(windows))]
fn attach_console() {}
