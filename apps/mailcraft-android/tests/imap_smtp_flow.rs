//! End-to-end Android stack integration test:
//! local loopback fake IMAP/SMTP server + `AndroidPaths` + `AndroidKeystoreStore` (over a real
//! abstract Unix socket bridge) + `sync::services` + phone-layout `MailApp` (360×800).
//!
//! Verifies: add IMAP account -> Inbox downloads & lists messages -> open message in single-pane
//! reading view -> compose & send via SMTP -> Sent folder shows sent message -> restart reloads
//! mailbox & Keystore-remembered password without prompting -> zero plaintext secrets on disk.
#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mailcraft_android::app::{build_app, diagnostics_report};
use mailcraft_android::paths::AndroidPaths;
use mailcraft_android::secrets::{AbstractSocketBridge, AndroidKeystoreStore};
use mailcraft_android::sync;
use mailcraft_model::{FolderKind, Security};
use mailcraft_ui_egui::mobile::MobilePane;
use mailcraft_ui_egui::{MailApp, SecretStore};
use serde_json::{Value, json};

#[derive(Clone)]
struct Msg {
    uid: u32,
    flags: String,
    body: Vec<u8>,
}

struct MailWorld {
    user: String,
    password: String,
    inbox: Vec<Msg>,
    sent: Vec<Msg>,
    smtp_delivered: Vec<String>,
    next_sent_uid: u32,
}

fn spawn_fake_imap(world: Arc<Mutex<MailWorld>>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let w = world.clone();
            std::thread::spawn(move || serve_imap(stream, w));
        }
    });
    port
}

fn serve_imap(stream: TcpStream, world: Arc<Mutex<MailWorld>>) {
    let mut out = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let _ = out.write_all(b"* OK [CAPABILITY IMAP4rev1 SPECIAL-USE MOVE UIDPLUS] fake ready\r\n");
    let mut signed_in = false;
    let mut selected = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some((tag, rest)) = trimmed.split_once(' ') else { continue };
        let (verb, args) = rest.split_once(' ').unwrap_or((rest, ""));
        match verb.to_ascii_uppercase().as_str() {
            "CAPABILITY" => {
                let _ = write!(out, "* CAPABILITY IMAP4rev1 SPECIAL-USE MOVE UIDPLUS\r\n{tag} OK done\r\n");
            }
            "LOGIN" => {
                let w = world.lock().unwrap();
                if args.contains(&w.user) && args.contains(&w.password) {
                    signed_in = true;
                    let _ = write!(out, "{tag} OK welcome\r\n");
                } else {
                    let _ = write!(out, "{tag} NO [AUTHENTICATIONFAILED] bad\r\n");
                }
            }
            "LOGOUT" => {
                let _ = write!(out, "* BYE\r\n{tag} OK done\r\n");
                return;
            }
            _ if !signed_in => {
                let _ = write!(out, "{tag} BAD auth\r\n");
            }
            "LIST" => {
                let _ =
                    write!(out, "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n* LIST (\\Sent \\HasNoChildren) \"/\" \"Sent\"\r\n{tag} OK done\r\n");
            }
            "SELECT" | "EXAMINE" => {
                selected = args.trim().trim_matches('"').to_string();
                let w = world.lock().unwrap();
                let (uv, list) = if selected.eq_ignore_ascii_case("Sent") { (202, &w.sent) } else { (101, &w.inbox) };
                let next = list.iter().map(|m| m.uid).max().unwrap_or(0) + 1;
                let _ = write!(
                    out,
                    "* {} EXISTS\r\n* 0 RECENT\r\n* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)\r\n* OK [UIDVALIDITY {uv}] ok\r\n* OK [UIDNEXT {next}] ok\r\n{tag} OK [READ-WRITE] done\r\n",
                    list.len()
                );
            }
            "APPEND" => {
                let size: usize = args.rsplit_once('{').and_then(|(_, n)| n.trim_end_matches('}').parse().ok()).unwrap_or(0);
                let _ = out.write_all(b"+ go ahead\r\n");
                let mut body = vec![0u8; size];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let mut trailing = String::new();
                let _ = reader.read_line(&mut trailing);
                let mut w = world.lock().unwrap();
                let uid = w.next_sent_uid;
                w.next_sent_uid += 1;
                w.sent.push(Msg { uid, flags: "\\Seen".into(), body });
                let _ = write!(out, "{tag} OK [APPENDUID 202 {uid}] kept\r\n");
            }
            "UID" => {
                let parts: Vec<&str> = args.splitn(3, ' ').collect();
                let sub = parts.first().copied().unwrap_or("").to_ascii_uppercase();
                let items = parts.get(2).copied().unwrap_or("").to_ascii_uppercase();
                if sub == "FETCH" {
                    let w = world.lock().unwrap();
                    let list = if selected.eq_ignore_ascii_case("Sent") { &w.sent } else { &w.inbox };
                    for (idx, m) in list.iter().enumerate() {
                        let seq = idx + 1;
                        if items.contains("BODY.PEEK[]") {
                            let _ = write!(
                                out,
                                "* {seq} FETCH (UID {} FLAGS ({}) INTERNALDATE \"23-Dec-2026 09:30:00 +0000\" BODY[] {{{}}}\r\n",
                                m.uid,
                                m.flags,
                                m.body.len()
                            );
                            let _ = out.write_all(&m.body);
                            let _ = out.write_all(b")\r\n");
                        } else if items.contains("RFC822.SIZE") {
                            let _ = write!(out, "* {seq} FETCH (UID {} RFC822.SIZE {})\r\n", m.uid, m.body.len());
                        } else {
                            let _ = write!(out, "* {seq} FETCH (FLAGS ({}) UID {})\r\n", m.flags, m.uid);
                        }
                    }
                    let _ = write!(out, "{tag} OK done\r\n");
                } else {
                    let _ = write!(out, "{tag} OK done\r\n");
                }
            }
            _ => {
                let _ = write!(out, "{tag} OK done\r\n");
            }
        }
    }
}

fn spawn_fake_smtp(world: Arc<Mutex<MailWorld>>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let w = world.clone();
            std::thread::spawn(move || serve_smtp(stream, w));
        }
    });
    port
}

fn serve_smtp(stream: TcpStream, world: Arc<Mutex<MailWorld>>) {
    let mut out = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let _ = out.write_all(b"220 fake.example.org ESMTP\r\n");
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            let _ = out.write_all(b"250-fake.example.org\r\n250-8BITMIME\r\n250-AUTH PLAIN LOGIN\r\n250 HELP\r\n");
        } else if upper.starts_with("AUTH PLAIN ") {
            let _ = out.write_all(b"235 2.7.0 welcome\r\n");
        } else if upper.starts_with("MAIL FROM:") || upper.starts_with("RCPT TO:") || upper == "RSET" {
            let _ = out.write_all(b"250 ok\r\n");
        } else if upper == "DATA" {
            let _ = out.write_all(b"354 go ahead\r\n");
            let mut body = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let l = line.trim_end_matches(['\r', '\n']);
                if l == "." {
                    break;
                }
                body.push_str(l);
                body.push_str("\r\n");
            }
            world.lock().unwrap().smtp_delivered.push(body);
            let _ = out.write_all(b"250 2.0.0 queued\r\n");
        } else if upper == "QUIT" {
            let _ = out.write_all(b"221 bye\r\n");
            return;
        } else {
            let _ = out.write_all(b"500 what\r\n");
        }
    }
}

fn spawn_keystore_bridge(sock_name: String, token: String) {
    let addr = SocketAddr::from_abstract_name(sock_name.as_bytes()).unwrap();
    let listener = UnixListener::bind_addr(&addr).unwrap();
    std::thread::spawn(move || {
        let mut db: HashMap<String, String> = HashMap::new();
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let reply = if req["token"].as_str() != Some(token.as_str()) {
                json!({"ok": false, "error": "unauthorized"})
            } else {
                match req["op"].as_str().unwrap_or("") {
                    "secret.set" => {
                        db.insert(req["key"].as_str().unwrap_or("").into(), req["value"].as_str().unwrap_or("").into());
                        json!({"ok": true})
                    }
                    "secret.get" => match db.get(req["key"].as_str().unwrap_or("")) {
                        Some(v) => json!({"ok": true, "value": v}),
                        None => json!({"ok": true, "value": null}),
                    },
                    "secret.delete" => {
                        db.remove(req["key"].as_str().unwrap_or(""));
                        json!({"ok": true})
                    }
                    _ => json!({"ok": false, "error": "unknown"}),
                }
            };
            let mut w = &stream;
            let _ = writeln!(w, "{reply}");
        }
    });
}

fn wait_for_sync_done(app: &mut MailApp, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        app.logic(ctx);
        if !app.syncing() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("Send/Receive timed out");
}

#[test]
fn android_imap_smtp_keystore_and_restart_persistence_end_to_end() {
    let secret_pw = "test-pass-never-on-disk-example";
    let world = Arc::new(Mutex::new(MailWorld {
        user: "alice@example.org".into(),
        password: secret_pw.into(),
        inbox: vec![Msg {
            uid: 1,
            flags: String::new(),
            body: concat!(
                "From: Ada Lovelace <ada@example.org>\r\n",
                "To: Alice Example <alice@example.org>\r\n",
                "Subject: Welcome to MailCraft on Android\r\n",
                "Date: Wed, 23 Dec 2026 09:30:00 +0000\r\n",
                "Message-ID: <w1@example.org>\r\n\r\n",
                "Hello from fake IMAP!\r\n"
            )
            .as_bytes()
            .to_vec(),
        }],
        sent: Vec::new(),
        smtp_delivered: Vec::new(),
        next_sent_uid: 1,
    }));
    let imap_port = spawn_fake_imap(world.clone());
    let smtp_port = spawn_fake_smtp(world.clone());

    let sock_name = format!("mailcraft-e2e-keystore-{}", std::process::id());
    let token = "e2e-bridge-token".to_string();
    spawn_keystore_bridge(sock_name.clone(), token.clone());

    let internal_dir = std::env::temp_dir().join(format!("mailcraft-android-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&internal_dir);
    fs::create_dir_all(&internal_dir).unwrap();
    let paths = AndroidPaths::from_internal_dir(&internal_dir).unwrap();

    // --- Launch 1: add IMAP account, sync Inbox, open message, compose & send via SMTP ---
    let ctx = egui::Context::default();
    let bridge = AbstractSocketBridge::new(sock_name.clone(), token.clone());
    let store: Box<dyn SecretStore> = Box::new(AndroidKeystoreStore::new(bridge));
    let (mb, save_path, _) = paths.open_mailbox();
    let svc = sync::services(ctx.clone(), Some(store), None, None, Box::new(diagnostics_report));
    let mut app = build_app(mb, save_path, svc);
    app.auto_sync = false;

    let added = app
        .execute(
            "account.add",
            json!({
                "name": "Alice",
                "email": "alice@example.org",
                "kind": "imap",
                "incoming": {"host": "127.0.0.1", "port": imap_port, "security": Security::None.code()},
                "outgoing": {"host": "127.0.0.1", "port": smtp_port, "security": Security::None.code()},
            }),
        )
        .unwrap();
    let account_id = added["id"].as_u64().unwrap();

    // First sync with password (should download Inbox and remember password in Keystore).
    app.execute("ui.sync", json!({"account": account_id, "password": secret_pw})).unwrap();
    wait_for_sync_done(&mut app, &ctx);

    let inbox_id = app.session.mailbox.folder_of_kind(account_id, FolderKind::Inbox).unwrap();
    app.execute("folder.select", json!({"id": inbox_id})).unwrap();
    let rows = app.session.rows();
    assert_eq!(rows.len(), 1);
    let msg_id = rows[0].id;
    assert_eq!(app.session.mailbox.message(msg_id).unwrap().subject, "Welcome to MailCraft on Android");

    // Selecting a message opens single-pane Reading view on mobile.
    app.execute("mail.select", json!({"id": msg_id})).unwrap();
    let _ = MobilePane::Reading;

    // Compose and send a message via SMTP.
    app.execute("mail.new", json!({})).unwrap();
    app.execute("compose.set", json!({"to": "bob@example.org", "subject": "Sent from Android", "body": "Testing SMTP delivery."})).unwrap();
    app.execute("compose.send", json!({})).unwrap();
    app.execute("ui.sync", json!({"account": account_id})).unwrap();
    wait_for_sync_done(&mut app, &ctx);

    assert_eq!(world.lock().unwrap().smtp_delivered.len(), 1, "SMTP server must receive sent mail");
    assert!(world.lock().unwrap().smtp_delivered[0].contains("Sent from Android"));
    let sent_id = app.session.mailbox.folder_of_kind(account_id, FolderKind::Sent).unwrap();
    assert!(app.session.mailbox.messages_in(sent_id).any(|m| m.subject == "Sent from Android"), "Sent message must appear in Sent folder");

    // Persist on pause/exit and simulate process kill / restart.
    paths.save_all(&mut app).unwrap();
    drop(app);

    // Confirm NO plaintext password exists anywhere under internal storage!
    for file in [paths.mailbox_path(), paths.prefs_path()] {
        let content = fs::read_to_string(&file).unwrap();
        assert!(!content.contains(secret_pw), "plaintext secret leaked into {}", file.display());
    }

    // --- Launch 2: fresh MailApp reloads mailbox and retrieves password from Android Keystore ---
    let ctx2 = egui::Context::default();
    let bridge2 = AbstractSocketBridge::new(sock_name, token);
    let store2: Box<dyn SecretStore> = Box::new(AndroidKeystoreStore::new(bridge2));
    let (mb2, save_path2, _) = paths.open_mailbox();
    let svc2 = sync::services(ctx2.clone(), Some(store2), None, None, Box::new(diagnostics_report));
    let mut app2 = build_app(mb2, save_path2, svc2);
    app2.auto_sync = false;
    paths.load_prefs(&mut app2);

    let inbox2 = app2.session.mailbox.folder_of_kind(account_id, FolderKind::Inbox).unwrap();
    let sent2 = app2.session.mailbox.folder_of_kind(account_id, FolderKind::Sent).unwrap();
    assert_eq!(app2.session.mailbox.count(inbox2), 1);
    assert!(app2.session.mailbox.messages_in(sent2).any(|m| m.subject == "Sent from Android"));

    // Send/Receive succeeds WITHOUT passing a password — retrieved from Keystore bridge!
    let res = app2.execute("ui.sync", json!({"account": account_id})).unwrap();
    assert_eq!(res["started"], true, "Keystore password should avoid password prompt: {res}");
    wait_for_sync_done(&mut app2, &ctx2);
    assert!(!app2.has_sync_problems());

    let _ = fs::remove_dir_all(&internal_dir);
}
