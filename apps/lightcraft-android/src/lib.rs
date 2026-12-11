//! LightCraft for Android phones and tablets (Galaxy A54, Galaxy Tab S9 FE and others, Android 8+).
//!
//! The desktop app itself, [`LightcraftApp`] with the library, develop, masks, export, slideshow
//! and print it has on the desktop, in a NativeActivity. What differs on Android:
//!
//! * Library: kept in the app's private storage ([`default_library`]); photos stay where they
//!   are. Another library opens from the menu.
//! * Files: every Open, Import, Folder and Save goes through an in-app chooser ([`chooser`]) over
//!   shared storage. The first start asks once for "All files access".
//! * Rendering: OpenGL ES (glow) draws the window; LightCraft's own GPU renderer finds its device
//!   (Vulkan) as on the desktop, or renders on the CPU.
//! * Settings (`ui.json`) and models live in the app's private storage and are saved whenever
//!   Android may stop the app, not only on exit.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// The app's name, as its messages say it.
pub const APP_NAME: &str = "LightCraft";

pub mod activity;
pub mod adaptive;
pub mod chooser;
pub mod crash;
pub mod gestures;
pub mod jvm;
pub mod shell;
pub mod storage;
pub mod system_picker;

use lightcraft_ui_egui::LightcraftApp;
use lightcraft_ui_egui::pick::{PickKind, PickRequest};

/// Where the library is kept unless the person opens another: the app's private storage, where
/// the catalog can be locked and written with no permission (Android's shared storage has no
/// file locks, so a library there opens with a warning every time). Photos stay where they are;
/// the library holds the catalog and previews. A library an earlier build made in
/// `Pictures/LightCraft Library` stays the one in use.
pub fn default_library() -> std::path::PathBuf {
    let pictures = std::path::Path::new(storage::SHARED_STORAGE).join("Pictures").join("LightCraft Library");
    if pictures.join("catalog.lock").exists() {
        return pictures;
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(private) => std::path::PathBuf::from(private).join("LightCraft Library"),
        None => pictures,
    }
}

/// `<config>/ui.json`, the desktop's settings file.
fn prefs_path() -> Option<std::path::PathBuf> {
    lightcraft_engine::config::config_dir().map(|d| d.join("ui.json"))
}

/// The app's file pickers, answered by the in-app chooser.
fn picker(chooser: chooser::Chooser) -> lightcraft_ui_egui::pick::Picker {
    Box::new(move |req: PickRequest| {
        let kind = match req.kind {
            PickKind::Files => chooser::Kind::Files,
            PickKind::File => chooser::Kind::File,
            PickKind::Folder => chooser::Kind::Folder,
            PickKind::Save => chooser::Kind::Save,
        };
        let mut request = chooser::Request::new(kind);
        request.title = req.title;
        request.file_name = req.file_name;
        if let Some((_, extensions)) = req.filter {
            request.extensions = extensions.iter().map(|e| e.to_ascii_lowercase()).collect();
        }
        let (paths_tx, paths_rx) = std::sync::mpsc::channel::<Vec<std::path::PathBuf>>();
        let (tx, rx) = std::sync::mpsc::channel();
        chooser.ask(request, paths_tx);
        // The app reads strings; the chooser answers paths. A small bridge thread converts them.
        std::thread::Builder::new()
            .name("file-chooser".into())
            .spawn(move || {
                let paths = paths_rx.recv().unwrap_or_default();
                let _ = tx.send(paths.into_iter().map(|p| p.to_string_lossy().into_owned()).collect());
            })
            .map_err(|e| format!("could not start the file chooser: {e}"))?;
        Ok(rx)
    })
}

/// The platform services the desktop's `session::services` gives, for Android.
fn services(ctx: &egui::Context, chooser: chooser::Chooser) -> lightcraft_ui_egui::Services {
    let url_ctx = ctx.clone();
    lightcraft_ui_egui::Services {
        picker: Some(picker(chooser)),
        open_url: Some(Box::new(move |url: &str| {
            url_ctx.open_url(egui::OpenUrl::new_tab(url));
            Ok(())
        })),
        // atomic (temp file + sync + rename), as on the desktop
        write_shared: Some(std::sync::Arc::new(lightcraft_engine::export::write_file)),
        write: Some(Box::new(lightcraft_engine::export::write_file)),
        write_new: Some(Box::new(lightcraft_engine::export::write_file_new)),
        png: Some(Box::new(|img: &lightcraft_raster::Rgba8| {
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap_or_default()
        })),
        ..Default::default()
    }
}

/// The library session, as the desktop opens a remembered or default library.
fn open_session(dir: &std::path::Path, first_start: bool) -> lightcraft_engine::Session {
    use lightcraft_engine::Session;
    let mut s = Session::new().with_fs().with_default_denoise_models().with_default_map_cache().with_system_clock();
    if let Err(e) = std::fs::create_dir_all(dir) {
        log::warn!("library folder {}: {e}", dir.display());
    }
    if let Err(e) = s.open_library(dir, first_start) {
        log::error!("library {} can't be opened: {e}", dir.display());
    }
    s = s.with_default_lens_database().with_lens_auto_download();
    s.face_models_dir = lightcraft_engine::config::default_face_models_dir();
    s.slide_templates_dir = lightcraft_engine::config::config_dir().map(|d| d.join(lightcraft_engine::slide_template::DIR_NAME));
    s.with_default_sam3_model()
}

/// LightCraft with what quitting does on the desktop (settings, library, background work), done
/// also whenever Android may stop the app.
pub struct LightCraft {
    pub app: LightcraftApp,
}

impl LightCraft {
    pub fn create(cc: &eframe::CreationContext<'_>, chooser: chooser::Chooser) -> Result<Self, String> {
        let prefs: Option<lightcraft_ui_egui::state::UiState> =
            prefs_path().and_then(|p| std::fs::read(p).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let first_start = prefs.is_none();
        let library = default_library();
        let session = open_session(&library, first_start);
        let mut app = LightcraftApp::new(session, services(&cc.egui_ctx, chooser));
        app.try_install_framework(&cc.egui_ctx)?;
        if let Some(ui) = prefs {
            app.ui = ui;
        }
        // Releases come as APKs; there is no in-place update on Android.
        app.set_startup_update_check(false);
        lightcraft_ui_egui::i18n::set_language(app.ui.language);
        app.gpu_notice = true;
        app.disk_space_notice = true;
        Ok(Self { app })
    }

    fn save_prefs(&self) {
        let Some(path) = prefs_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match serde_json::to_vec_pretty(&self.app.ui) {
            Ok(bytes) => {
                if let Err(e) = lightcraft_engine::export::write_file(&path.to_string_lossy(), &bytes) {
                    log::warn!("settings: {e}");
                }
            }
            Err(e) => log::warn!("settings: {e}"),
        }
    }
}

impl eframe::App for LightCraft {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Color32::from_rgb(12, 12, 12).to_normalized_gamma_f32()
    }
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.drain_ui_completions(ctx);
        self.app.logic(ctx);
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.app.drain_ui_completions(ctx);
        self.app.raw_input_hook(ctx, raw);
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
    }
    /// Android stops a backgrounded app without warning: eframe calls this when the app is paused
    /// and every half minute, so settings are kept then too.
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.save_prefs();
    }
    fn auto_save_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_prefs();
        if let Err(e) = self.app.session.close_library() {
            log::error!("saving the library failed: {e}");
        }
        if !self.app.shutdown(std::time::Duration::from_secs(2)) {
            log::warn!("quit: background work was still running");
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    use winit::platform::android::activity::AndroidApp;

    struct Activity(AndroidApp);

    impl super::shell::Platform for Activity {
        fn content_rect(&self) -> Option<[i32; 4]> {
            let r = self.0.content_rect();
            Some([r.left, r.top, r.right, r.bottom])
        }
        fn soft_keyboard(&self, show: bool) {
            if show { self.0.show_soft_input(true) } else { self.0.hide_soft_input(true) }
        }
    }

    /// The entry point NativeActivity calls (`android.app.lib_name` in the manifest).
    #[allow(unsafe_code)]
    #[unsafe(no_mangle)]
    fn android_main(app: AndroidApp) {
        // The activity itself (ndk_context only has the application): every Java call needs it.
        crate::jvm::set(app.vm_as_ptr(), app.activity_as_ptr());
        android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("LightCraft"));
        // A crash leaves a line in the log and in Android/data/<app id>/files/crash.txt.
        crate::crash::install(app.external_data_path());
        set_folders(app.internal_data_path().as_deref());
        let options = eframe::NativeOptions {
            android_app: Some(app.clone()),
            renderer: eframe::Renderer::Glow,
            persistence_path: app.internal_data_path().map(|d| d.join("lightcraft-window.ron")),
            ..Default::default()
        };
        let result = eframe::run_native(
            "LightCraft",
            options,
            Box::new(move |cc| {
                let chooser = crate::chooser::Chooser::default();
                let lightcraft = super::LightCraft::create(cc, chooser.clone())?;
                let mut shell = super::shell::AndroidShell::new(lightcraft, Box::new(Activity(app)));
                shell.chooser = Some(chooser);
                // The emulator test runs the app's own File > Import Photos, so the whole path is tested.
                shell.on_test = Some(Box::new(|lightcraft, _ctx| {
                    log::info!("TEST: running file.addPhotos");
                    let result = lightcraft_ui_egui::menus::run_ui_command(&mut lightcraft.app, "file.addPhotos", &serde_json::json!({}));
                    log::info!("TEST: file.addPhotos answered {result:?}");
                }));
                Ok(Box::new(shell))
            }),
        );
        if let Err(e) = result {
            log::error!("LightCraft stopped: {e}");
        }
        // Android may start the activity again in this same process, and winit's event loop can
        // be made only once: leave, so the next start is a fresh process. Settings and
        // documents were saved by on_exit above.
        std::process::exit(0);
    }

    /// Android sets neither HOME nor the XDG folders the settings, models and caches are found
    /// from: HOME is the shared storage, the XDG folders the app's private storage.
    fn set_folders(private: Option<&std::path::Path>) {
        // HOME too is private: recovery, autosave and whatever else the app keeps under it must be
        // writable with no permission. Files are reached through Android's picker, not by path.
        let mut vars = Vec::new();
        if let Some(private) = private {
            vars.extend([
                ("HOME", private.to_path_buf()),
                ("XDG_DATA_HOME", private.join("data")),
                ("XDG_CONFIG_HOME", private.join("config")),
                ("XDG_CACHE_HOME", private.join("cache")),
            ]);
        }
        for (key, path) in vars {
            let _ = std::fs::create_dir_all(&path);
            #[allow(unsafe_code)]
            // SAFETY: android_main runs this before eframe or LightCraft start any thread.
            unsafe {
                std::env::set_var(key, path);
            }
        }
    }
}
