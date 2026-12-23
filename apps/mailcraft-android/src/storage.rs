//! Paths come from Context.getFilesDir(), not HOME or external storage.
use std::path::{Path, PathBuf};

use mailcraft_engine::{Session, store};
use mailcraft_model::Mailbox;
use mailcraft_ui_egui::{MailApp, Services, UiState};

pub fn private_dir(files: Option<&Path>) -> Result<PathBuf, &'static str> {
    files.filter(|p| p.is_absolute()).map(|p| p.join("mailcraft")).ok_or("Android private storage is unavailable")
}

pub fn open(dir: &Path, services: Services) -> Result<MailApp, String> {
    let path = dir.join("mailbox.mailcraft");
    // Don't treat a failed open as a fresh install and overwrite the owner's mail.
    let (mailbox, missing) = if path.try_exists().map_err(|_| "Cannot inspect the mailbox")? {
        let opened = store::open(&path)?;
        (opened.mailbox, opened.unavailable)
    } else {
        (Mailbox::with_local_account("", ""), 0)
    };
    let mut session = Session::new(mailbox);
    session.path = Some(path);
    let mut app = MailApp::new(session, services);
    app.autosave = true;
    app.offer_setup = true;
    if let Ok(file) = std::fs::File::open(dir.join("ui.json")) {
        use std::io::Read as _;
        if let Ok(prefs) = serde_json::from_reader::<_, UiState>(file.take(1024 * 1024)) {
            app.apply_prefs(prefs);
        }
    }
    if missing != 0 {
        app.status("Some message bodies or attachments are unavailable.");
    }
    Ok(app)
}

pub fn save(app: &mut MailApp, dir: &Path) -> Result<(), String> {
    if app.session.compose.as_ref().is_some_and(|draft| draft.dirty) {
        app.execute("compose.saveDraft", serde_json::json!({}))?;
    }
    app.save_on_exit()?;
    let bytes = serde_json::to_vec(&app.prefs()).map_err(|_| "Cannot encode preferences")?;
    store::write_atomic(&dir.join("ui.json"), &bytes).map_err(|_| "Cannot save preferences".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_shared_storage_fallback() {
        assert!(private_dir(None).is_err());
        assert!(private_dir(Some(Path::new("files"))).is_err());
        let root = tempfile::tempdir().unwrap();
        assert_eq!(private_dir(Some(root.path())).unwrap(), root.path().join("mailcraft"));
    }

    #[test]
    fn a_dirty_draft_survives_process_death() {
        let root = tempfile::tempdir().unwrap();
        let mut app = open(root.path(), Services::default()).unwrap();
        app.execute("mail.new", json!({})).unwrap();
        app.execute("compose.set", json!({"subject":"Before suspension"})).unwrap();
        save(&mut app, root.path()).unwrap();
        drop(app);
        let app = open(root.path(), Services::default()).unwrap();
        assert!(app.session.mailbox.messages.values().any(|m| m.draft && m.subject == "Before suspension"));
        assert!(root.path().join("ui.json").is_file());
    }

    #[test]
    fn damaged_mailboxes_are_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mailbox.mailcraft");
        std::fs::write(&path, b"incomplete").unwrap();
        assert!(open(root.path(), Services::default()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"incomplete");
    }
}
