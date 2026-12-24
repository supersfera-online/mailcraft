# MailCraft architecture

> **Last reviewed:** 2026-12-24 · **Last updated:** 2026-12-24 · **Change:** minor (Android safe area) · **Target:** Microsoft Outlook (Microsoft 365)

How MailCraft is built today. Rules for working in the code are in [`AGENTS.md`](../AGENTS.md). The
shape — layers, "everything is a command", the swappable egui front end, the control channel, MCP,
`xtask` gates — is WordCraft's, applied to mail.

## Layers

13 crates, 4 apps and `xtask` (`cargo xtask stats` prints lines and tests per crate). Layering is
enforced by `cargo xtask layers`: a crate may only depend on crates in lower layers (one exception
inside L3: `net` drives `proto`), and nothing below L6 depends on egui, eframe, winit or rfd.

| Layer | Crate | Job |
|---|---|---|
| L0 | `time` | Dates and times without a clock dependency: proleptic Gregorian maths, weekdays, ISO weeks, RFC 5322 and ISO 8601 text, list and group labels; time zones (`Zone`: the IANA database with its history, built in; Windows' names for zones; offsets; the system's zone), the only place the zone library is used; `now()` and the system's zone are the only calls that ask the system (or the browser) |
| L0 | `control-key` | Per-window control-port key files shared by the app and the MCP bridge |
| L1 | `model` | The mailbox: accounts, folders, messages, contacts, calendars, events with recurrence, tasks, categories, rules, signatures; edit primitives (`move_message`, `delete_folder`…), conversations, the search query language, `repair()` for whatever a file held, and the sync data types |
| L1 | `html` | Hostile HTML mail → display blocks (`parse`), plain text (`to_text`) and the line a message list shows (`preview`, `text_preview`); plain text → blocks and HTML; entities; the safe-URL rule |
| L2 | `mime` | RFC 5322 / MIME reader and writer (`.eml`), encoded words, RFC 2231 parameters, charsets, mbox |
| L2 | `ical` | iCalendar reader and writer: events, to-dos, recurrence rules, alarms, attendees |
| L2 | `vcard` | vCard 2.1/3.0/4.0 reader, 3.0 writer |
| L3 | `proto` | IMAP4rev1 and SMTP clients over any `Read + Write` stream (no sockets, so they test against scripted transcripts and build for wasm) |
| L3 | `net` | TCP + TLS (rustls), sending through SMTP, two-way IMAP synchronisation, OAuth sign-in, MX lookup, Microsoft Graph (`graph`); empty on wasm |
| L4 | `engine` | `Session` (mailbox, selection, view, the message being written, undo), the **command registry** (`cmd/*.rs`), the message list (`list.rs`), the Outlook feature catalog (`catalog.rs`), the sample mailbox, file dispatch (`io.rs`) |
| L5 | `mcp` | MCP server: tools over the command registry; headless or bridged to the running app |
| L6 | `ui-egui` | The front end: title bar with search, ribbon, module bar, folder pane, message list, reading pane, composer, calendar, people, tasks, Backstage, dialogs, themes, control channel, headless `ui_shot` example |
| apps | `mailcraft` | Desktop app (eframe + wgpu; logging, window geometry, native dialogs, Send/Receive thread, control server) |
| apps | `mailcraft-cli` | `info`, `folders`, `list`, `show`, `import`, `export`, `convert`, `run`, `sync`, `commands`, `parity`, `mcp` |
| apps | `mailcraft-web` | Browser build (eframe web runner, WebGPU with WebGL2 fallback; browser storage, file picker, downloads) |
| apps | `mailcraft-android` | [Android NativeActivity](../packaging/android/README.md), foreground Send/Receive, private files and Keystore |

Android uses the same `MailApp` and commands. The width of the usable content
area decides whether Mail shows one pane or the desktop layout, including on
resizable windows and tablets. The Kotlin activity handles Android input,
insets and lifecycle events; Rust owns the editor, selection and mailbox.
The window lays out inside those insets, so the phone toolbar stays clear of
the status bar and the gesture bar.
`Services` calls `mailcraft-net` on worker threads. The Android host does not
start a control socket, run background jobs or offer Microsoft sign-in.

## Data flow

1. **Open:** the desktop app reads `<settings>/mailbox.mailcraft` (JSON) through `engine::io`;
   `Mailbox::repair` makes whatever the file held consistent. The browser reads the same JSON from
   its storage. Other files (`.eml`, `.mbox`, `.ics`, `.vcf`) come in through `file.import`.
2. **Act:** every user-visible action is a command id run through `Session::run` (ribbon,
   shortcuts, command search, CLI, control channel and MCP all dispatch by id). `Session::run`
   snapshots the mailbox for undo — items are `Arc`-shared, so a snapshot copies pointers, not mail —
   restores it if the command fails, and catches an escaped panic the same way (never-crash
   standard).
3. **Show:** the front end reads session state each frame. The message list is computed by
   `engine::list` (filter, search, sort, conversations, group headings) and cached on the mailbox
   revision and the view; only the rows on screen are laid out. A message's body is turned into
   display blocks by `html` and painted as formatted text: nothing in a message runs or is fetched.
4. **Send/Receive:** `sync.request` (pure) says what to do; a host thread runs `net::sync`, which
   sends the Outbox through SMTP and downloads new mail and flag changes over IMAP with `proto`
   and `mime`; `sync.apply` (pure) takes the result in and runs the rules on new Inbox mail. The
   engine and the UI never touch a socket, which is why they build for the browser.
5. **Save:** the desktop app writes the mailbox file a few seconds after each change and on
   exit; the browser writes to its storage; File › Save As and the exports write other files (a
   download in the browser).

## Decisions worth knowing

- **Event times are wall-clock times, and the mailbox says whose clock.** `Event::start` and
  `end` are clock times in the zone the calendar is shown in, which `Mailbox::zone` names; a
  timed event is the moment that clock time is there (`Event::instants`; `start_repeated` says
  which, in an hour the clocks show twice), and a whole-day event is its days. When the zone
  the calendar is shown in changes (the computer travels, or File › Options names another),
  `Session::settle_zone` has `Mailbox::rebase` rewrite every timed event by the new clock: the
  moments stay, nothing is marked as changed for a server, and a series is pinned to the zone it
  was written in (`Event::start_zone`), so that it goes on repeating by that clock. A mailbox
  without the stamp (written before 2026-10-12) is read as it always was, by this computer's
  clock, and only stamped. Everything that converts goes through `mailcraft_model::zoned`.
- **Conversations are grouped by topic** (the subject without `RE:`/`FW:` prefixes) within an
  account, as the incumbent does, not by `References` chains.
- **A mailbox file, and its content beside it.** On the desktop `mailbox.mailcraft` is JSON holding
  everything but content; bodies and attachments over a kilobyte are write-once files named by
  their SHA-256 in `mailbox.mailcraft.blobs/` (`crates/engine/src/store.rs`). A save after a read
  mark writes a few megabytes on a background thread, atomically; a self-contained single file is
  still what the browser, exports and `file.saveAs` use. Everything is in memory while the app
  runs, which is the next limit (see `docs/gaps.md`).
- **A Send/Receive arrives in pieces.** `mailcraft_net::sync_with` emits what was sent, what the
  server was told, then mail folder by folder (the Inbox first, newest first, fifty at a time),
  each piece safe to apply by itself (`apply_sync_part`), so mail shows while the rest is on its
  way and a run that is cut short loses nothing: the UID bookkeeping only advances past what was
  handed over.
- **Microsoft Graph beside the mail protocols.** For an account that signs in with Microsoft, the
  host first asks Graph to send the Outbox and, every quarter of an hour, for the calendar and
  contacts (`crates/net/src/graph.rs`); the engine merges them as server-kept, read-only items
  (`cmd/remote.rs`, `Origin`). Mail itself still goes over IMAP.
- **A Microsoft account kept in step through Graph alone (R3, behind a switch for testing).**
  With `MAILCRAFT_GRAPH_MAIL=1` (`Session::graph_mail`) a Microsoft account is
  `AccountKind::Microsoft`: no mail servers, never IMAP or SMTP ([ADR 0002](adr/0002-graph-mail-for-microsoft-accounts.md)).
  Its folders and messages are known by server ids, beside what the server last said of them
  (`ServerFolder` on `Folder::server`, `ServerMessage` on `Message::server`;
  [ADR 0003](adr/0003-server-ids-and-changes-from-the-last-synced-state.md)); a change made here is
  the difference between the two, and only what comparing can't show waits in
  `Mailbox::queued` (a folder deleted for good). The request and answer are Graph's own, beside
  the IMAP ones (`GraphMailRequest`, `FolderChange`, `GraphMailResult`, `FolderListing` in
  `crates/model/src/sync.rs`): `sync.graphRequest` / `graph_mail_request` and `sync.applyGraph` /
  `apply_graph_mail` (`crates/engine/src/cmd/graph_mail.rs`) are pure, and
  `mailcraft_net::graph::sync_folders` (`crates/net/src/graph/mail.rs`) does the talking on the
  host's Graph job: the changes first, then a walk of every folder (hidden and search folders
  left out, the tree from where each was found, names whole). What comes back is taken in by
  server id; the server wins but for what was changed here and hasn't reached it; a listing that
  didn't finish removes nothing. Every request of the mail code asks for immutable ids and goes by
  `graph::pace`: one gate per mailbox (4 requests at once, 2 for background work, all paused
  while the server says it is busy) and one retry policy by kind (reads and same-every-time
  changes again after `Retry-After`, a POST never by itself). The token is asked for with
  `Mail.ReadWrite` (`oauth::refresh_graph_mail`, `Resource::GraphMail`) for these accounts only.
  R3.1 covers the folders; mail comes in R3.2.
- **The Favorites are Outlook's, read and never written.** For the same accounts the host also
  reads which folders the owner keeps under Favorites in Outlook (`crates/net/src/graph/favorites.rs`:
  one configuration item of the mailbox, of which one entry is read with an XML reader that
  takes no DTD and expands no entity, then each folder looked up by its id, twenty to a batch).
  What crosses to the engine is where each folder is (its path of names, and which special
  folder it is), never an id: `sync.applyFavorites` finds the mailbox's own folders for them and
  keeps the list in the server's order (`Mailbox::favorites_from_server`), beside the favourites
  marked here, which are kept as they are and shown again whenever the server's list can't be
  had or the owner prefers them (`view.favorites`). The window asks with its other Graph jobs,
  at most every quarter of an hour (`crates/ui-egui/src/favorites_sync.rs`); the two permissions
  it takes are asked for by themselves, on the owner's say-so, never with a sign-in.
- **One way of reading them.** Graph is the only way, for an account of an organisation as for
  a personal one: there is no setting of the account for it and no choice in the window.
  Whether an account is an organisation's is still read from the directory its sign-in names
  (the identity token's `tid`), for the address an administrator is sent to when the
  organisation has to approve the program first ([`approval`](../crates/ui-egui/src/approval.rs)).
  A mailbox written by 0.2.0 or 0.2.1, when Exchange Web Services was a second way an owner could
  choose, may say `favoritesSource` for an account: it is read into
  `Account::retired_favorites_choice`, never written back, and the owner is told once that the
  Favorites now come through Graph (`Mailbox::take_retired_favorites_choices`, by `file.open`
  and by the desktop app as it starts).
- **A server's "yes" to a calendar change is checked.** A change made here is noted
  (`Mailbox::event_changes`), sent by the host, and then noted once more as something to be seen
  (`Mailbox::event_checks`): the downloads that follow have to show the event as it was sent.
  Until one does, a download leaves the event as it is here (an answer may be older than the
  change); after three that don't, the event is put back to what the server has and the owner is
  told. A waiting change that can't be sent any more is given up with a word, never silently
  (`cmd/remote.rs`: `check_sent`, `tidy_changes`). The tests hold all of it against
  `mailcraft_net::graph::standin`, which takes only what the documented service takes.
- **Two-way sync without a journal of everything.** Flags are compared with what the server last
  said (`Message::synced`): a flag changed here since then goes up, one changed there comes down,
  and here wins when both did. Moves and permanent deletes can't be seen by comparing, so the
  mailbox keeps them as `Mailbox::pending` until a run has told the server (`RemoteOp` in
  `SyncRequest`, answered in `SyncResult`). A server copy of a message that is already here (sent
  mail the server files itself, a move the server gave no new UID for) is matched to it rather
  than added. Nothing is expunged without UIDPLUS, and undo history ends at a move, delete or
  send that reached the server. Not pushed yet: folder renames and deletes, drafts, categories.
- **Secrets stay out of our files.** A password or an OAuth refresh token lives in memory, and in
  the operating system's credential store when the owner wants it remembered (`Services::secrets`;
  Windows, macOS, and the Secret Service on Linux and FreeBSD; a store that can't be used is
  `StoreTrouble`, said once a session). The mailbox file, `ui.json` and logs never hold one.
- **Signing in on the provider's page.** Microsoft accounts use OAuth 2.0 (authorization code with
  PKCE, a loopback redirect, the system's browser) and XOAUTH2. The engine only knows that an
  account signs in that way (`Account::oauth`); the host with sockets does it and hands tokens in.
- **Plain-text composing.** Rich text needs an editor component the project does not have yet.

## Testing and gates

- Unit tests in every crate; property tests feeding arbitrary bytes to the readers (`mime`,
  `ical`, `vcard`, `proto`) and round-tripping what the writers produce; in-process fake IMAP and
  SMTP servers on loopback for `net`; `engine/src/tests.rs::hostile_params_never_panic` runs every
  command with junk params; an MCP acceptance test drives a realistic triage through the protocol.
- `cargo xtask ci`: fmt, clippy `-D warnings`, tests, asset attribution, layering, wasm build.
- `cargo xtask parity` regenerates [`parity-checklist.md`](parity-checklist.md); a test keeps the
  catalog percentage above a floor that only rises.
- GitHub Actions (shared `storytold/craft-common-actions` workflows): packaging lint, FreeBSD and
  Windows ARM64 when build files change, release builds on pushes to `release`.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-10-11 | major | First architecture doc |
| 2026-10-12 | patch | `html` also makes the line a message list shows (`preview`, `text_preview`) |
| 2026-10-12 | minor | Calendar changes are checked against what comes down; the strict Graph stand-in |
| 2026-10-12 | minor | Time zones (M3.5): `time::Zone`, the mailbox's zone stamp and how stored times are read |
| 2026-10-13 | minor | The Favorites of Outlook (M4.2): `graph::favorites` in `net`, the server's list in the mailbox, `favorites_sync` in the front end |
| 2026-10-13 | minor | The owner chooses how they are read (M4.3): `ews` in `net` (Exchange Web Services, until 1 April 2027), `Account::favorites_source`, the choice and its job in the front end |
| 2026-10-15 | minor | Sign-ins remembered on Linux and FreeBSD (R5): the Secret Service behind `Services::secrets`, and `SecretStore::take_trouble` for a store that can't be used |
| 2026-10-15 | minor | Exchange Web Services removed (R2): Graph is the one way of reading the Favorites; a mailbox that chose the other opens and says so once |
| 2026-10-15 | minor | R3.1: `AccountKind::Microsoft` behind the switch for testing; server ids (`ServerFolder`, `ServerMessage`, `Mailbox::queued`); Graph's own sync types; `graph::mail` and `graph::pace` in `net`; `cmd/graph_mail.rs` in the engine |
| 2026-12-23 | minor | AND12: Android host boundary and shared phone layout |
| 2026-12-24 | minor | AND16: the window lays out inside the Android safe area |
