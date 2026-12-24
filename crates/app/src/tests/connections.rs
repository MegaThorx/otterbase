use std::{
    cell::RefCell,
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    rc::Rc,
    sync::{Arc, Mutex},
};

use futures_lite::future::block_on;
use gpui_kit::{
    App, Context, Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _,
};
use otterbase_core::{
    ConnectionProfile, Core, Credentials, Environment, Password, Remember, SshSettings, parse_url,
};
use otterbase_store::{
    Folder, HistoryFilter, MemorySecrets, SecretKey, SecretKind, Secrets as _, Store,
};
use uuid::Uuid;

use super::TestApp;
use crate::{
    features::query::{self, QueryEditor},
    guard,
    state::{
        State,
        connections::{ConnectionState, Connections, ConnectionsEvent},
    },
};

fn profile(name: &str) -> ConnectionProfile {
    let mut profile = ConnectionProfile::new(parse_url("postgres://a@localhost/b").unwrap().0);
    profile.name = name.into();
    profile
}

/// Asks everyone for their password in plain text, notes down all they send,
/// and refuses them.
struct Curious {
    port: u16,
    heard: Arc<Mutex<Vec<u8>>>,
}

impl Curious {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let notes = heard.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = Self::listen(stream, &notes);
            }
        });
        Self { port, heard }
    }

    fn listen(mut stream: TcpStream, notes: &Mutex<Vec<u8>>) -> std::io::Result<()> {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer)?;
        notes.lock().unwrap().extend(&buffer[..count]);
        stream.write_all(b"R\0\0\0\x08\0\0\0\x03")?;
        let count = stream.read(&mut buffer)?;
        notes.lock().unwrap().extend(&buffer[..count]);
        let error = b"SFATAL\0C28P01\0Mno\0\0";
        stream.write_all(b"E")?;
        stream.write_all(&(error.len() as u32 + 4).to_be_bytes())?;
        stream.write_all(error)
    }

    fn heard(&self, text: &str) -> bool {
        let heard = self.heard.lock().unwrap();
        heard
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    }
}

impl TestApp {
    /// Waits for a question. Whether it says that a saved password isn't used.
    #[track_caller]
    fn is_asked_again(&mut self) -> bool {
        self.wait(|window, cx| window.has_active_dialog(cx));
        self.update(|window, _| !window.find_all("outdated").is_empty())
    }

    #[track_caller]
    fn decline(&mut self) {
        self.press("escape");
        // It is still drawn for a moment while it closes.
        self.wait(|window, cx| {
            !window.has_active_dialog(cx) && window.find_all("outdated").is_empty()
        });
    }

    fn connections<T>(
        &mut self,
        act: impl FnOnce(&mut Connections, &mut Context<Connections>) -> T,
    ) -> T {
        self.update(|_, cx| State::global(cx).connections.clone().update(cx, act))
    }

    fn state(&mut self, id: Uuid) -> ConnectionState {
        self.connections(|connections, _| connections.state(id))
    }

    fn has_dialog(&mut self) -> bool {
        self.update(|window, cx| window.has_active_dialog(cx))
    }

    fn run(&mut self, sql: &str, on: Uuid) -> Entity<QueryEditor> {
        self.update(|window, cx| {
            let editor = query::open(sql, Some(on), window, cx);
            editor.update(cx, QueryEditor::run);
            editor
        })
    }

    /// What ran on a connection, the newest first.
    fn history(&mut self, id: Uuid) -> Vec<String> {
        let filter = HistoryFilter {
            connection_id: Some(id),
            ..HistoryFilter::default()
        };
        let entries = self.store.history().list(filter).recv_blocking().unwrap();
        entries.into_iter().map(|entry| entry.sql).collect()
    }

    #[track_caller]
    fn wait_for_history(&mut self, id: Uuid, count: usize) {
        for _ in 0..500 {
            self.wait(|_, _| true);
            if self.history(id).len() == count {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("{:?}", self.history(id));
    }
}

#[gpui_kit::test]
fn folders_hold_connections_and_folders(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let folder = |name: &str, parent| Folder {
        id: Uuid::new_v4(),
        parent,
        name: name.into(),
    };
    let work = folder("Work", None);
    let shop = folder("Shop", Some(work.id));
    let old = folder("Old", None);
    let (first, second) = (profile("First"), profile("Second"));
    let (work_id, shop_id, old_id) = (work.id, shop.id, old.id);
    let (first_id, second_id) = (first.id, second.id);
    app.connections(|connections, cx| {
        for folder in [work, shop, old] {
            connections.save_folder(folder, cx);
        }
        for profile in [first, second] {
            connections.save(profile, cx);
        }
        connections.move_connection(first_id, Some(shop_id), None, cx);
        connections.move_connection(second_id, Some(shop_id), Some(first_id), cx);
        connections.move_folder(old_id, None, Some(work_id), cx);
        // Neither into itself nor into what it holds.
        connections.move_folder(work_id, Some(shop_id), None, cx);
        connections.move_folder(work_id, Some(work_id), None, cx);
        assert!(connections.is_inside(shop_id, work_id));
        assert!(!connections.is_inside(work_id, shop_id));
    });

    let look = |connections: &Connections| {
        let folders: Vec<_> = connections.folders().map(|f| (f.id, f.parent)).collect();
        let profiles: Vec<_> = connections.profiles().map(|p| (p.id, p.folder)).collect();
        (folders, profiles)
    };
    let (folders, profiles) = app.connections(|connections, _| look(connections));
    let order: Vec<_> = folders.iter().map(|(id, _)| *id).collect();
    assert_eq!(order, [old_id, work_id, shop_id]);
    assert_eq!(folders[1].1, None);
    assert_eq!(
        profiles,
        [(second_id, Some(shop_id)), (first_id, Some(shop_id))]
    );

    // All of it is still there after a restart.
    let mut app = TestApp::start(app.quit(), &mut cx.new_app());
    app.connections(|connections, cx| {
        assert_eq!(look(connections), (folders, profiles));
        connections.remove_folder(shop_id, cx);
        assert!(connections.profiles().all(|p| p.folder == Some(work_id)));
        connections.remove_folder(work_id, cx);
        assert!(connections.profiles().all(|p| p.folder.is_none()));
        assert_eq!(connections.folders().count(), 1);
    });
}

#[gpui_kit::test]
fn passwords_are_where_the_user_wants_them(cx: &mut TestAppContext) {
    let keychain = Arc::new(MemorySecrets::default());
    let mut app = TestApp::start_with(Store::in_memory(), keychain.clone(), cx);
    let mut profile = profile("a");
    profile.remember = Remember::Keychain;
    let id = profile.id;
    let key = SecretKey {
        connection: id,
        kind: SecretKind::Password,
    };
    let given = Credentials::password(Some(Password::new("secret")));
    let is_kept = || keychain.get(key).unwrap().is_some();

    app.connections(|connections, cx| connections.save_with(profile, given, cx));
    app.wait(|_, _| is_kept());
    app.connections(|connections, cx| connections.set_remember(id, Remember::Session, cx));
    app.wait(|_, _| !is_kept());
    // It was still known, so it can go back.
    app.connections(|connections, cx| connections.set_remember(id, Remember::Keychain, cx));
    app.wait(|_, _| is_kept());
    app.connections(|connections, cx| connections.remove(id, cx));
    app.wait(|_, _| !is_kept());
}

#[gpui_kit::test]
fn a_saved_password_never_reaches_another_server(cx: &mut TestAppContext) {
    let keychain = Arc::new(MemorySecrets::default());
    let mut app = TestApp::start_with(Store::in_memory(), keychain.clone(), cx);
    let (first, second, third) = (Curious::start(), Curious::start(), Curious::start());
    let at = |server: &Curious| {
        let url = format!("postgres://me@127.0.0.1:{}/b?sslmode=disable", server.port);
        parse_url(&url).unwrap().0
    };
    let mut profile = profile("a");
    profile.remember = Remember::Keychain;
    profile.params = at(&first);
    let id = profile.id;
    let given = Credentials::password(Some(Password::new("old-secret")));
    let saved = profile.clone();
    app.connections(|connections, cx| {
        connections.save_with(saved, given, cx);
        drop(connections.open(id, cx));
    });
    // The server it is for gets it, so the others would show if they did.
    assert!(!app.is_asked_again());
    assert!(first.heard("old-secret"));
    app.decline();

    // Saved with another port, and opened.
    profile.params = at(&second);
    let saved = profile.clone();
    app.connections(|connections, cx| {
        connections.save(saved, cx);
        drop(connections.open(id, cx));
    });
    assert!(app.is_asked_again());
    app.input("new-secret");
    app.press("enter");
    app.wait(|_, _| second.heard("new-secret"));
    // Now it was refused, which is another reason to ask.
    app.wait(|window, cx| window.has_active_dialog(cx) && window.find_all("outdated").is_empty());
    app.decline();

    // Tested without saving, also as another user of the same server.
    let mut other_user = profile.clone();
    other_user.params = at(&first);
    other_user.params.user = "you".into();
    let mut elsewhere = profile.clone();
    elsewhere.params = at(&third);
    first.heard.lock().unwrap().clear();
    for changed in [elsewhere.clone(), other_user] {
        let test = app
            .connections(|connections, cx| connections.test(changed, Credentials::default(), cx));
        assert!(app.is_asked_again());
        app.decline();
        drop(test);
    }

    // Saved together with another place to keep it in, and after a restart.
    elsewhere.remember = Remember::Session;
    app.connections(|connections, cx| {
        connections.save(elsewhere.clone(), cx);
        drop(connections.open(id, cx));
    });
    assert!(app.is_asked_again());
    app.decline();
    elsewhere.remember = Remember::Keychain;
    app.connections(|connections, cx| connections.save(elsewhere, cx));
    let key = SecretKey {
        connection: id,
        kind: SecretKind::Password,
    };
    let store = app.quit();
    let mut app = TestApp::start_with(store, keychain.clone(), &mut cx.new_app());
    app.connections(|connections, cx| drop(connections.open(id, cx)));
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.decline();
    for server in [&first, &second, &third] {
        assert!(server.heard("user"));
        assert!(!server.heard("old-secret"));
    }
    // Whatever is still kept says which server it is for.
    if let Some(kept) = keychain.get(key).unwrap() {
        assert!(kept.reveal().contains(&first.port.to_string()));
    }
}

/// Otherwise a warning or a protection would be missing there.
#[gpui_kit::test]
fn other_databases_are_like_their_connection(cx: &mut TestAppContext) {
    let keychain = Arc::new(MemorySecrets::default());
    let mut app = TestApp::start_with(Store::in_memory(), keychain.clone(), cx);
    let (first, second) = (Curious::start(), Curious::start());
    let at = |server: &Curious, more: &str| {
        let url = format!("postgres://me@127.0.0.1:{}/b?{more}", server.port);
        parse_url(&url).unwrap().0
    };
    let mut base = profile("Live");
    base.remember = Remember::Keychain;
    base.environment = Environment::Production;
    base.params = at(&first, "sslmode=disable");
    let id = base.id;
    let given = Credentials::password(Some(Password::new("old-secret")));
    let saved = base.clone();
    let other = app.connections(|connections, cx| {
        connections.save_with(saved, given, cx);
        let other = connections.add_database(id, "other", cx).unwrap();
        assert_eq!(connections.add_database(other, "other", cx), Some(other));
        other
    });

    // It uses the password of its connection, and asks with its own name.
    app.connections(|connections, cx| drop(connections.open(other, cx)));
    assert!(!app.is_asked_again());
    assert!(first.heard("old-secret"));
    app.decline();
    // Production is production in every database.
    let answer = app.update(|_, cx| guard::allows(other, "drop table a", cx));
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("enter");
    assert!(app.has_dialog());
    app.press("escape");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    drop(answer);

    // The password doesn't follow to another server, whichever is opened.
    base.params = at(&second, "sslmode=disable");
    let saved = base.clone();
    app.connections(|connections, cx| {
        connections.save(saved, cx);
        drop(connections.open(other, cx));
    });
    assert!(app.is_asked_again());
    app.decline();
    assert!(second.heard("user"));
    assert!(!second.heard("old-secret"));

    // Whatever changes about the connection changes there, too.
    base.params = at(&second, "sslmode=verify-full&sslrootcert=/a/ca.crt");
    base.params.read_only = true;
    base.params.ssh = Some(SshSettings {
        host: "jump".into(),
        ..SshSettings::default()
    });
    base.environment = Environment::Staging;
    app.connections(|connections, cx| {
        connections.save(base.clone(), cx);
        connections.set_remember(other, Remember::Session, cx);
        base.remember = Remember::Session;
        assert_eq!(connections.profile(id), Some(&base));
        let mut expected = base.clone();
        expected.id = other;
        expected.name = "Live / other".into();
        expected.params.database = "other".into();
        assert_eq!(connections.profile(other), Some(&expected));
        // It can't be changed by itself.
        expected.params.read_only = false;
        connections.save(expected, cx);
        assert!(connections.profile(other).unwrap().params.read_only);
        connections.move_connection(other, None, Some(id), cx);
        assert_eq!(connections.profiles().next().unwrap().id, id);
    });
    let kept = |connection| {
        let key = SecretKey {
            connection,
            kind: SecretKind::Password,
        };
        keychain.get(key).unwrap().is_some()
    };
    app.wait(|_, _| !kept(id));
    assert!(!kept(other));

    // It isn't in the list of connections after a restart.
    let mut app = TestApp::start(app.quit(), &mut cx.new_app());
    app.connections(|connections, cx| {
        assert!(connections.profile(id).is_some());
        let other = connections.add_database(id, "other", cx).unwrap();
        connections.set_active(other, cx);
        connections.remove(id, cx);
        assert_eq!(connections.profiles().count(), 0);
        assert_eq!(connections.active(), None);
    });
}

/// Typed in for one database, a password is good for all of the server.
#[gpui_kit::test]
fn databases_of_a_server_share_the_password(cx: &mut TestAppContext) {
    if std::env::var_os("OTTERBASE_TEST_CONN").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN is not set");
        return;
    }
    for remember in [Remember::Keychain, Remember::Never] {
        let keychain = Arc::new(MemorySecrets::default());
        let mut app = TestApp::start_with(Store::in_memory(), keychain.clone(), &mut cx.new_app());
        let url = "postgres://scram_user@127.0.0.1:55441/postgres?sslmode=require";
        let mut base = ConnectionProfile::new(parse_url(url).unwrap().0);
        base.remember = remember;
        let id = base.id;
        let other = app.connections(|connections, cx| {
            connections.save(base, cx);
            let other = connections.add_database(id, "template1", cx).unwrap();
            drop(connections.open(other, cx));
            other
        });
        app.wait(|window, cx| window.has_active_dialog(cx));
        app.input("otter");
        app.press("enter");
        let is_open = |cx: &App, id| {
            State::global(cx).connections.read(cx).state(id) == ConnectionState::Open
        };
        app.wait(|_, cx| is_open(cx, other));
        let kept = |connection| {
            let key = SecretKey {
                connection,
                kind: SecretKind::Password,
            };
            keychain.get(key).unwrap().is_some()
        };
        if remember == Remember::Keychain {
            app.wait(|_, _| kept(id));
        }
        app.connections(|connections, cx| drop(connections.open(id, cx)));
        app.wait(|_, cx| is_open(cx, id));
        assert!(!app.has_dialog());
        assert!(!kept(other));
        assert_eq!(kept(id), remember == Remember::Keychain);
    }
}

/// Settings that change while a connection is open count once it is lost.
#[gpui_kit::test]
fn a_password_does_not_follow_a_lost_connection(cx: &mut TestAppContext) {
    if std::env::var_os("OTTERBASE_TEST_CONN").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN is not set");
        return;
    }
    let mut app = TestApp::start(Store::in_memory(), cx);
    let name = Uuid::new_v4();
    let url = format!(
        "postgres://scram_user@127.0.0.1:55441/postgres?sslmode=require&application_name={name}"
    );
    let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let id = profile.id;
    let saved = profile.clone();
    let given = Credentials::password(Some(Password::new("otter")));
    app.connections(|connections, cx| {
        connections.save_with(saved, given, cx);
        drop(connections.open(id, cx));
    });
    let is = |cx: &App, state: fn(&ConnectionState) -> bool| {
        state(&State::global(cx).connections.read(cx).state(id))
    };
    app.wait(|_, cx| is(cx, |state| *state == ConnectionState::Open));

    let server = Curious::start();
    profile.params.host = "127.0.0.1".into();
    profile.params.port = server.port;
    profile.params.tls.mode = otterbase_core::TlsMode::Disable;
    app.connections(|connections, cx| connections.save(profile, cx));
    let ends = format!(
        "select pg_terminate_backend(pid) from pg_stat_activity \
         where application_name = '{name}' and pid <> pg_backend_pid()"
    );
    app.run(&ends, id);
    // Nobody may be there to answer, so it only fails.
    app.wait(|_, cx| is(cx, |state| matches!(state, ConnectionState::Failed(_))));
    assert!(server.heard("scram_user"));
    app.connections(|connections, cx| drop(connections.open(id, cx)));
    assert!(app.is_asked_again());
    app.decline();
    assert!(!server.heard("otter\0"));
}

/// Otherwise the next query could go to another server than the user thinks.
#[gpui_kit::test]
fn the_tree_does_not_take_back_the_active_connection(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let (first, second) = (profile("First"), profile("Second"));
    let (first_id, second_id) = (first.id, second.id);
    let active = |app: &mut TestApp| app.connections(|connections, _| connections.active());
    app.connections(|connections, cx| {
        connections.save(first, cx);
        connections.save(second, cx);
        connections.set_active(second_id, cx);
    });
    app.press("ctrl-shift-e");
    app.press("down");
    app.press("home");
    assert_eq!(active(&mut app), Some(first_id));
    app.connections(|connections, cx| connections.set_active(second_id, cx));
    app.press("ctrl-t");
    assert_eq!(active(&mut app), Some(second_id));
}

/// The server asks for a password, the app for a confirmation, and a lost
/// connection comes back.
#[gpui_kit::test]
fn on_production(cx: &mut TestAppContext) {
    if std::env::var_os("OTTERBASE_TEST_CONN").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN is not set");
        return;
    }
    // The name tells its sessions from those of other test runs.
    let name = Uuid::new_v4();
    let url = format!(
        "postgres://scram_user@127.0.0.1:55441/postgres?sslmode=require&application_name={name}"
    );
    let ends = format!(
        "select pg_terminate_backend(pid) from pg_stat_activity \
         where application_name = '{name}' and pid <> pg_backend_pid()"
    );
    let end = move |app: &mut TestApp, id| drop(app.run(&ends, id));
    asks_on_production(&url, "create temp table guarded ()", end, cx);
}

const MYSQL: &str = "mysql://password_user@127.0.0.1:55341/?ssl-mode=required";
const MARIADB: &str = "mysql://password_user@127.0.0.1:55342/?ssl-mode=required";

#[gpui_kit::test]
fn on_production_with_mysql(cx: &mut TestAppContext) {
    if std::env::var_os("OTTERBASE_TEST_CONN_MYSQL").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN_MYSQL is not set");
        return;
    }
    let end = |_: &mut TestApp, _| {
        let core = Core::new().unwrap();
        let session = core.connect(&MYSQL.replace("password_user", "root"));
        let session = session.recv_blocking().unwrap().unwrap();
        let sessions = "select group_concat('kill ', id separator ';') \
                        from information_schema.processlist where user = 'password_user'";
        let kills = block_on(session.fetch(sessions)).unwrap();
        let kills = kills.iter().next().unwrap().text(0).to_owned();
        // Some may be gone already.
        for kill in kills.split(';') {
            let _ = block_on(session.fetch(kill));
        }
    };
    asks_on_production(MYSQL, "do sleep(0)", end, cx);
}

/// A session that is opened later needs the new one, and so does the next
/// time.
#[gpui_kit::test]
fn a_password_that_changed_meanwhile_is_kept(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("OTTERBASE_TEST_MYSQL_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_MYSQL_URL is not set");
        return;
    };
    let keychain = Arc::new(MemorySecrets::default());
    let mut app = TestApp::start_with(Store::in_memory(), keychain.clone(), cx);
    let core = Core::new().unwrap();
    let root = block_on(core.connect(&url).recv()).unwrap().unwrap();
    let run = |sql: &str| block_on(root.fetch(sql)).unwrap();
    run("drop user if exists app_changing");
    run("create user app_changing identified by 'old'");

    let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    profile.params.user = "app_changing".into();
    profile.params.database = String::new();
    profile.remember = Remember::Keychain;
    let id = profile.id;
    let key = SecretKey {
        connection: id,
        kind: SecretKind::Password,
    };
    let given = Credentials::password(Some(Password::new("old")));
    app.connections(|connections, cx| {
        connections.save_with(profile, given, cx);
        drop(connections.open(id, cx));
    });
    app.wait(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.state(id) == ConnectionState::Open
    });
    let kept = || {
        let kept = keychain.get(key).unwrap();
        kept.map(|kept| kept.reveal().to_owned())
    };
    app.wait(|_, _| kept().is_some_and(|kept| kept.contains("old")));
    run("alter user app_changing identified by 'new'");
    let session = app.connections(|connections, _| {
        let connection = connections.connection(id).unwrap();
        connection.open_session()
    });
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.input("new");
    app.press("enter");
    block_on(session.recv()).unwrap().unwrap();
    app.wait(|_, _| kept().is_some_and(|kept| kept.contains("new")));
    run("drop user app_changing");
}

/// Both servers have the same user with the same password, so a password that
/// went to the wrong one would let us in without a question.
#[gpui_kit::test]
fn a_mysql_password_stays_with_its_server(cx: &mut TestAppContext) {
    if std::env::var_os("OTTERBASE_TEST_CONN_MYSQL").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN_MYSQL is not set");
        return;
    }
    let mut app = TestApp::start(Store::in_memory(), cx);
    let mut profile = ConnectionProfile::new(parse_url(MYSQL).unwrap().0);
    profile.remember = Remember::Keychain;
    let id = profile.id;
    let given = Credentials::password(Some(Password::new("otter")));
    let saved = profile.clone();
    app.connections(|connections, cx| {
        connections.save_with(saved, given, cx);
        drop(connections.open(id, cx));
    });
    app.wait(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.state(id) == ConnectionState::Open
    });
    app.connections(|connections, cx| connections.close(id, cx));
    app.connections(|connections, cx| drop(connections.open(id, cx)));
    app.wait(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.state(id) == ConnectionState::Open
    });
    assert!(!app.has_dialog());

    profile.params = parse_url(MARIADB).unwrap().0;
    app.connections(|connections, cx| {
        connections.close(id, cx);
        connections.save(profile, cx);
        drop(connections.open(id, cx));
    });
    assert!(app.is_asked_again());
    app.decline();
    assert_ne!(app.state(id), ConnectionState::Open);
}

/// `writes` is something harmless that isn't known to be. `end` ends all
/// sessions of the connection.
fn asks_on_production(
    url: &str,
    writes: &str,
    end: impl Fn(&mut TestApp, Uuid),
    cx: &mut TestAppContext,
) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
    profile.name = "Live".into();
    profile.environment = Environment::Production;
    let id = profile.id;
    app.connections(|connections, cx| {
        connections.save(profile, cx);
        drop(connections.open(id, cx));
    });

    // Not answering means not connecting.
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("escape");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    assert_eq!(app.state(id), ConnectionState::Closed);

    // The question goes away once nobody waits for the answer.
    app.connections(|connections, cx| drop(connections.open(id, cx)));
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.connections(|connections, cx| connections.close(id, cx));
    app.wait(|window, cx| !window.has_active_dialog(cx));

    app.connections(|connections, cx| drop(connections.open(id, cx)));
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.input("otter");
    app.press("enter");
    let is_open = |cx: &App| {
        let connections = &State::global(cx).connections;
        connections.read(cx).state(id) == ConnectionState::Open
    };
    app.wait(|_, cx| is_open(cx));

    let reads = "select 1";
    app.run(reads, id);
    app.wait_for_history(id, 1);
    assert!(!app.has_dialog());

    // An ordinary change needs a yes.
    app.run(writes, id);
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("escape");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    app.run(writes, id);
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.update(|window, cx| window.click("run-anyway", cx));
    app.wait_for_history(id, 2);
    assert_eq!(app.history(id), [writes, reads]);

    // One that destroys something needs the name.
    let destroys = "drop table if exists guarded";
    app.run(destroys, id);
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("enter");
    assert!(app.has_dialog());
    app.input("Live");
    app.press("enter");
    app.wait_for_history(id, 3);
    assert!(!app.has_dialog());

    // Events, as it can be back before anyone looks.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let events = seen.clone();
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        cx.subscribe(&connections, move |_, event, _| match event {
            ConnectionsEvent::Closed { lost: true, .. } => events.borrow_mut().push("lost"),
            ConnectionsEvent::Opened(_) => events.borrow_mut().push("opened"),
            _ => {}
        })
        .detach();
    });
    end(&mut app, id);
    // Without asking for the password again.
    app.wait(|_, _| *seen.borrow() == ["lost", "opened"]);
    assert!(!app.has_dialog());
}
