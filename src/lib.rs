pub mod engine;
pub mod ui;

use adw::prelude::*;
use gtk::gio;
use std::cell::RefCell;
use std::rc::Rc;

pub const APP_ID: &str = "io.github.shiraayuki.inkpdf";

pub fn run() -> gtk::glib::ExitCode {
    // Sandboxed subprocess entry points (see engine::pdf_worker) - re-
    // invocations of this very binary. Dispatched before any GTK/libadwaita
    // init: workers never open a display connection at all.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(engine::pdf_worker::RENDER_WORKER_ARG) {
        engine::pdf_worker::run_render_worker();
    }
    if args.get(1).map(String::as_str) == Some(engine::pdf_worker::EXPORT_WORKER_ARG) {
        let dest = args.get(2).expect("export worker needs a destination path");
        engine::pdf_worker::run_export_worker(dest.into());
    }
    if args.get(1).map(String::as_str) == Some(engine::pdf_worker::SANDBOX_SELFTEST_ARG) {
        engine::sandbox::run_selftest();
    }

    engine::perf::start();
    #[cfg(windows)]
    draw_with_the_gpu();
    adw::init().expect("failed to initialize libadwaita");
    // The app icon, installed under the app ID (on Windows from the icons
    // bundled next to the program), for window lists and the About dialog.
    gtk::Window::set_default_icon_name(APP_ID);

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    // One window: started again, the program brings up the one there is,
    // which knows what is open and unsaved in it.
    let window: Rc<RefCell<Option<ui::window::WindowUi>>> = Rc::default();
    let the_window = move |app: &adw::Application| {
        if app.windows().is_empty() {
            window.take();
        }
        let ui = window.borrow_mut().get_or_insert_with(|| ui::window::build(app)).clone();
        ui.present();
        ui
    };

    {
        let the_window = the_window.clone();
        app.connect_activate(move |app| {
            the_window(app);
        });
    }

    app.connect_open(move |app, files, _hint| {
        let ui = the_window(app);
        let paths: Vec<_> = files.iter().filter_map(|file| file.path()).collect();
        // Each in a tab of its own beside any tabs reopened from last time
        // (or back to the one it is already open in), the first on show.
        for path in paths.iter().chain(paths.first().filter(|_| paths.len() > 1)) {
            ui.open_from_browser(path, false);
        }
    });

    app.run()
}

/// Lets GTK draw the window with OpenGL on Windows. GTK 4 does that there
/// only through Direct Composition, which it leaves off unless GDK_DEBUG
/// asks for it ("dcomp"), and so draws in software instead - slow on a
/// tablet's high-resolution screen. Asked for here, GTK picks OpenGL and
/// still falls back to software if OpenGL can't start. Whoever sets
/// GSK_RENDERER chooses for themselves and is left alone.
///
/// Runs before GTK starts and before any other thread does, as changing
/// the environment needs.
#[cfg(windows)]
fn draw_with_the_gpu() {
    if std::env::var_os("GSK_RENDERER").is_some() {
        return;
    }
    let debug = std::env::var("GDK_DEBUG").unwrap_or_default();
    if debug.split([',', ':', ';', ' ']).any(|flag| flag.eq_ignore_ascii_case("dcomp")) {
        return;
    }
    let debug = if debug.is_empty() { "dcomp".to_string() } else { format!("{debug},dcomp") };
    // SAFETY: no other thread is running yet (see above).
    unsafe { std::env::set_var("GDK_DEBUG", debug) };
}
