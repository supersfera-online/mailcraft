//! Exercise the same host callbacks as the APK, with only loopback mail.
#![cfg(not(target_arch = "wasm32"))]

#[allow(dead_code)]
#[path = "../../../crates/net/src/fake.rs"]
mod fake;

use fake::{Fake, FakeImap, FakeMailbox, FakeMessage, FakeSmtp, ImapWorld, SmtpWorld};
use mailcraft_engine::cmd::account::{SyncTotals, apply_sync_part, sync_request};
use mailcraft_model::FolderKind;
use mailcraft_ui_egui::MailApp;
use serde_json::json;

const USER: &str = "ada@example.org";

// Invented challenge for the loopback servers only.
fn challenge() -> String {
    USER.split('@').next().unwrap().chars().rev().collect()
}

fn servers() -> (FakeImap, FakeSmtp) {
    let message = FakeMessage {
        uid: 1,
        flags: String::new(),
        internal_date: "1-Jul-2026 09:52:37 +0000".into(),
        body: b"From: Bob <bob@example.org>\r\nTo: Ada <ada@example.org>\r\nSubject: Lunch on Friday\r\n\
                Message-ID: <lunch@example.org>\r\nDate: Wed, 01 Jul 2026 09:52:37 +0000\r\n\
                Content-Type: text/plain; charset=utf-8\r\n\r\nShall we meet by the fountain at noon?\r\n"
            .to_vec(),
        claimed_size: None,
    };
    let folder = |name: &str, flags: &str, messages| FakeMailbox {
        raw: name.into(),
        flags: flags.into(),
        uid_validity: 1,
        next_uid: 0,
        messages,
        refuse_open: false,
    };
    let imap = Fake::imap(ImapWorld {
        user: USER.into(),
        password: challenge(),
        uidplus: true,
        mailboxes: vec![
            folder("INBOX", "\\HasNoChildren", vec![message]),
            folder("Sent", "\\HasNoChildren \\Sent", vec![]),
            folder("Trash", "\\HasNoChildren \\Trash", vec![]),
        ],
        ..Default::default()
    });
    let smtp = Fake::smtp(SmtpWorld { user: USER.into(), password: challenge(), auth: true, ..Default::default() });
    (imap, smtp)
}

fn sync(app: &mut MailApp, account: u64) {
    let mut request = sync_request(&app.session, account).unwrap();
    request.password = challenge();
    let rx = app.services.sync.as_ref().unwrap()(request);
    let mut totals = SyncTotals::default();
    loop {
        let piece = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert!(piece.errors.is_empty());
        let last = !piece.partial;
        apply_sync_part(&mut app.session, &mut totals, piece).unwrap();
        if last {
            break;
        }
    }
}

#[test]
fn test_account_receive_and_send() {
    let (imap, smtp) = servers();
    let mut app = mailcraft_android::create_app(&egui::Context::default());
    let params = json!({
        "email": USER, "displayName": "Ada",
        "incoming": {"host": "127.0.0.1", "port": imap.port, "security": "none"},
        "outgoing": {"host": "127.0.0.1", "port": smtp.port, "security": "none"},
    });
    let id = app.execute("account.add", params).unwrap()["id"].as_u64().unwrap();
    let account = app.session.mailbox.account(id).unwrap().clone();
    let check = app.services.test_account.as_ref().unwrap()(account, challenge());
    assert!(check.recv_timeout(std::time::Duration::from_secs(20)).unwrap().is_ok());
    sync(&mut app, id);
    let inbox = app.session.mailbox.folder_of_kind(id, FolderKind::Inbox).unwrap();
    let mail = app.session.mailbox.messages.values().find(|m| m.folder == inbox).unwrap();
    assert_eq!(mail.subject, "Lunch on Friday");
    assert!(mail.body.text.contains("fountain"));
    app.execute("mail.select", json!({"id":mail.id})).unwrap();
    app.execute("mail.reply", json!({})).unwrap();
    app.execute("compose.set", json!({"body":"See you there."})).unwrap();
    app.execute("compose.send", json!({})).unwrap();
    sync(&mut app, id);
    assert_eq!(smtp.world().delivered.len(), 1);
    let sent = app.session.mailbox.folder_of_kind(id, FolderKind::Sent).unwrap();
    assert!(app.session.mailbox.messages.values().any(|m| m.folder == sent && m.subject.contains("Lunch")));
}

#[test]
#[ignore = "interactive servers for the emulator; see packaging/android/README.md"]
fn emulator_servers() {
    let (imap, smtp) = servers();
    println!("adb reverse tcp:1143 tcp:{}", imap.port);
    println!("adb reverse tcp:1025 tcp:{}", smtp.port);
    println!("Enter prints counts; q stops the servers.");
    for line in std::io::stdin().lines() {
        if !matches!(line, Ok(s) if s.is_empty()) {
            break;
        }
        println!("IMAP connections: {}, SMTP deliveries: {}", imap.world().connections, smtp.world().delivered.len());
    }
}
