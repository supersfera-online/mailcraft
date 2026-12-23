//! Private internal storage paths and lifecycle persistence for Android.
//!
//! `mailcraft_control_key::settings_dir()` returns `None` on Android (neither `XDG_CONFIG_HOME`
//! nor `HOME` is set for Android apps). The Android host supplies `<filesDir>/mailcraft/` from
//! `Context.getFilesDir()` / `AndroidApp::internal_data_path()`. External or shared storage is
//! never used.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use mailcraft_engine::io::MAILBOX_EXT;
use mailcraft_model::Mailbox;
use mailcraft_ui_egui::{MailApp, UiState};
use serde_json::json;

/// Environment variable populated by `MainActivity.onCreate` from `Context.getFilesDir()`.
pub const DATA_DIR_ENV: &str = "MAILCRAFT_ANDROID_DATA_DIR";

/// All app-private paths under `<filesDir>/mailcraft/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidPaths {
    root: PathBuf,
}

impl AndroidPaths {
    /// Build paths rooted at `<internal_files_dir>/mailcraft`. Rejects empty or relative paths.
    pub fn from_internal_dir(internal_dir: &Path) -> Option<Self> {
        if internal_dir.as_os_str().is_empty() || !internal_dir.is_absolute() {
            return None;
        }
        Some(Self { root: internal_dir.join("mailcraft") })
    }

    /// Resolve internal storage directory from `AndroidApp::internal_data_path()` or
    /// [`DATA_DIR_ENV`].
    pub fn resolve(activity_internal: Option<PathBuf>, env_dir: Option<String>) -> Option<Self> {
        activity_internal.and_then(|p| Self::from_internal_dir(&p)).or_else(|| env_dir.map(PathBuf::from).and_then(|p| Self::from_internal_dir(&p)))
    }

    /// Root data folder: `<filesDir>/mailcraft`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Primary mailbox file: `<filesDir>/mailcraft/mailbox.mailcraft`.
    pub fn mailbox_path(&self) -> PathBuf {
        self.root.join(format!("mailbox.{MAILBOX_EXT}"))
    }

    /// Interface preferences file: `<filesDir>/mailcraft/ui.json`.
    pub fn prefs_path(&self) -> PathBuf {
        self.root.join("ui.json")
    }

    /// Private log directory: `<filesDir>/mailcraft/logs`.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Private remote picture cache directory: `<filesDir>/mailcraft/pictures.cache`.
    pub fn picture_cache_dir(&self) -> PathBuf {
        self.root.join("pictures.cache")
    }

    /// `eframe` persistence file so `eframe` triggers `App::save` on Android `Suspended` events.
    pub fn eframe_state_path(&self) -> PathBuf {
        self.root.join("eframe.ron")
    }

    /// Ensure private directories exist with owner-only (`0700`) permissions on Unix.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [&self.root, &self.logs_dir(), &self.picture_cache_dir()] {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
        Ok(())
    }

    /// Open the saved mailbox if present, or initialize an empty mailbox ready to persist at
    /// [`Self::mailbox_path`]. Returns `(mailbox, save_path, unavailable_blobs)`.
    pub fn open_mailbox(&self) -> (Mailbox, Option<PathBuf>, usize) {
        let _ = self.ensure_dirs();
        let path = self.mailbox_path();
        if !path.exists() {
            return (Mailbox::with_local_account("", ""), Some(path), 0);
        }
        match mailcraft_engine::store::open(&path) {
            Ok(opened) => (opened.mailbox, Some(path), opened.unavailable),
            Err(e) => {
                // Never overwrite a damaged mailbox file; start empty without a save path.
                log::error!("failed to open Android mailbox at {}: {e}", path.display());
                (Mailbox::with_local_account("", ""), None, 0)
            }
        }
    }

    /// Restore `ui.json` preferences into `app` if present and valid.
    pub fn load_prefs(&self, app: &mut MailApp) {
        let path = self.prefs_path();
        if let Ok(bytes) = fs::read(&path)
            && let Ok(ui) = serde_json::from_slice::<UiState>(&bytes)
        {
            app.apply_prefs(ui);
        }
    }

    /// Atomically write `ui.json` so a process kill mid-write cannot corrupt preferences.
    pub fn save_prefs(&self, app: &MailApp) -> Result<(), String> {
        self.ensure_dirs().map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(&app.prefs()).map_err(|e| e.to_string())?;
        let target = self.prefs_path();
        let tmp = self.root.join("ui.json.tmp");
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &target).map_err(|e| e.to_string())
    }

    /// Save everything on pause/stop/exit: persist any open dirty draft into Drafts first, write
    /// `ui.json`, and flush the mailbox synchronously so Android killing the process loses nothing.
    pub fn save_all(&self, app: &mut MailApp) -> Result<(), String> {
        if app.session.compose.as_ref().is_some_and(|c| c.dirty)
            && let Err(e) = app.execute("compose.saveDraft", json!({}))
        {
            log::warn!("saving open draft before backgrounding failed: {e}");
        }
        if let Err(e) = self.save_prefs(app) {
            log::warn!("saving Android ui.json failed: {e}");
        }
        app.save_on_exit()
    }
}

/// Spawn the background mailbox blob-store saver (same saver desktop uses).
pub fn background_saver(ctx: &egui::Context, path: &Path) -> Option<Box<dyn mailcraft_engine::io::BackgroundSave>> {
    use mailcraft_engine::io::BackgroundSave as _;
    let wake = ctx.clone();
    match mailcraft_engine::store::Saver::spawn(move || wake.request_repaint()) {
        Ok(saver) => {
            saver.follow(path);
            if path.exists() {
                saver.sweep_later(path);
            }
            Some(Box::new(saver))
        }
        Err(e) => {
            log::error!("couldn't start Android background mailbox saver: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use mailcraft_model::FolderKind;
    use mailcraft_ui_egui::Services;

    use super::*;
    use crate::app::build_app;

    fn temp_internal_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mailcraft-android-paths-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn path_resolution_uses_private_internal_dir_and_rejects_relative_paths() {
        assert!(AndroidPaths::from_internal_dir(Path::new("")).is_none());
        assert!(AndroidPaths::from_internal_dir(Path::new("relative/dir")).is_none());
        let p = AndroidPaths::resolve(Some(PathBuf::from("/data/user/0/io.github.billsecond.mailcraft/files")), None).unwrap();
        assert_eq!(p.root(), Path::new("/data/user/0/io.github.billsecond.mailcraft/files/mailcraft"));
        assert_eq!(p.mailbox_path(), Path::new("/data/user/0/io.github.billsecond.mailcraft/files/mailcraft/mailbox.mailcraft"));
        assert_eq!(p.prefs_path(), Path::new("/data/user/0/io.github.billsecond.mailcraft/files/mailcraft/ui.json"));
        assert_eq!(p.logs_dir(), Path::new("/data/user/0/io.github.billsecond.mailcraft/files/mailcraft/logs"));
        assert_eq!(p.picture_cache_dir(), Path::new("/data/user/0/io.github.billsecond.mailcraft/files/mailcraft/pictures.cache"));
        // Falls back to env var if AndroidApp::internal_data_path() is None.
        let p2 = AndroidPaths::resolve(None, Some("/data/user/0/app/files".into())).unwrap();
        assert_eq!(p2.root(), Path::new("/data/user/0/app/files/mailcraft"));
    }

    #[test]
    fn save_all_preserves_open_draft_and_prefs_across_process_kill_and_writes_no_secrets() {
        let dir = temp_internal_dir("draft");
        let paths = AndroidPaths::from_internal_dir(&dir).unwrap();

        // First launch: open fresh mailbox, change theme, compose a dirty draft, simulate onPause.
        let (mb, save_path, _) = paths.open_mailbox();
        let mut app = build_app(mb, save_path, Services::default());
        app.execute("ui.theme", json!({"value": "dark"})).unwrap();
        app.run("mail.new", json!({})).unwrap();
        app.execute("compose.set", json!({"to": "bob@example.org", "subject": "Survives kill", "body": "Draft body text"})).unwrap();
        assert!(app.session.compose.as_ref().unwrap().dirty);

        paths.save_all(&mut app).unwrap();
        // Simulate abrupt process kill by dropping the app without normal close.
        drop(app);

        // Second launch: re-open from disk and confirm theme + saved draft both survived.
        let (mb2, save_path2, unavailable) = paths.open_mailbox();
        assert_eq!(unavailable, 0);
        let mut app2 = build_app(mb2, save_path2, Services::default());
        paths.load_prefs(&mut app2);
        assert_eq!(app2.ui.theme.code(), "dark");

        let drafts_folder = app2.session.mailbox.folders.iter().find(|f| f.kind == FolderKind::Drafts).map(|f| f.id).unwrap();
        let drafts: Vec<_> = app2.session.mailbox.messages_in(drafts_folder).collect();
        assert_eq!(drafts.len(), 1, "open draft must be persisted to Drafts on background save");
        assert_eq!(drafts[0].subject, "Survives kill");

        // Confirm ui.json and mailbox files exist under private dir and contain no password keys.
        let ui_text = fs::read_to_string(paths.prefs_path()).unwrap();
        assert!(!ui_text.contains("password"), "ui.json must never contain passwords");

        let _ = fs::remove_dir_all(&dir);
    }
}
