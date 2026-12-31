//! The Connections window: saved connections on the left, the form on the right.

use std::path::PathBuf;
use std::sync::Arc;

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use crate::mac_menu::{MacContextMenu as _, Menu};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

use crate::ui;
use crate::{CancelQuery, Commit, ConnectSelected, DeleteConnection, NewConnection, SelectNextConnection, SelectPrevConnection, TestConnection};

/// The form's width cap, so fields stay a readable length in a big window.
const FORM_MAX_W: f32 = 560.;
/// The bars under the list and the form: one height, so their lines meet.
const FOOTER_H: f32 = 48.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Postgres,
    Sqlite,
}

/// How a Postgres server is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Through {
    Direct,
    Ssh,
    Kubernetes,
    /// An older connection's own command, one that isn't a plain `ssh` or `kubectl`.
    /// Not offered for new ones.
    Script,
}

pub struct ConnectionsView {
    store: ConfigStore,
    config: Config,
    /// `None` = editing a new, unsaved connection.
    selected: Option<ConnectionId>,
    /// The list's order, fixed when the window opens (most recent first) so rows
    /// don't jump around while it stays open. New connections go on top.
    order: Vec<ConnectionId>,
    kind: Kind,
    ssl: SslMode,
    read_only: bool,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    /// Postgres: a script run first (port-forward, tunnel), any number of lines.
    through: Through,
    ssh_server: Entity<InputState>,
    kube_resource: Entity<InputState>,
    kube_namespace: Entity<InputState>,
    kube_context: Entity<InputState>,
    /// For the menus beside those fields.
    ssh_hosts: Vec<String>,
    kube_contexts: Vec<String>,
    start_command: Entity<EditorState>,
    /// SQLite: the file, on this Mac or (`remote`) on `ssh_server`.
    path: Entity<InputState>,
    remote: bool,
    /// The selected connection has a password in the Keychain.
    has_password: bool,
    status: Option<Status>,
    busy: bool,
    /// The connect or test in progress: Cancel stops it.
    attempt: Option<db::Abort>,
    /// Bumped by Cancel, so a result that still arrives is dropped.
    attempt_gen: u64,
    /// The connection list: ↑/↓ move, Enter connects, ⌘⌫ deletes.
    list_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

enum Status {
    Working(String),
    /// A test that passed, and what it connected to with which password typed: other
    /// details are another matter.
    Passed(String, Box<Target>, SharedString),
    Error(String),
}

pub fn open(cx: &mut App) {
    open_with(None, cx);
}

/// The preference with the connection to open at launch: the last one that was opened,
/// until it is disconnected.
pub const REOPEN: &str = "reopen_connection";

/// Connect as when Livingstone was last used, or show the Connections window.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub fn open_at_launch(cx: &mut App) {
    let last = ui::pref_text(REOPEN, "", cx);
    let last = config_store().load().ok().and_then(|c| c.connections.iter().find(|c| c.id.0.to_string() == last).map(|c| c.id));
    // (LIVINGSTONE_AUTOCONNECT says which itself.)
    match last.filter(|_| crate::dev_var_os("LIVINGSTONE_AUTOCONNECT").is_none()) {
        // The window is only in the way if this takes a moment.
        Some(id) => open_after(Some(id), std::time::Duration::from_millis(600), cx),
        None => open(cx),
    }
}

/// Open the Connections window and connect to a saved connection straight away
/// (the command palette's "Connection" entries).
pub fn open_and_connect(id: ConnectionId, cx: &mut App) {
    open_with(Some(id), cx);
}

/// The one Connections window, while it's open.
#[derive(Default)]
struct Open(Option<(AnyWindowHandle, WeakEntity<ConnectionsView>)>);
impl Global for Open {}

fn open_with(connect: Option<ConnectionId>, cx: &mut App) {
    open_after(connect, std::time::Duration::ZERO, cx);
}

/// `quiet`: how long to keep the window hidden, if it is still there then.
fn open_after(connect: Option<ConnectionId>, quiet: std::time::Duration, cx: &mut App) {
    // Already open: bring it forward (and connect, if asked) instead of opening another.
    if let Some((handle, view)) = cx.default_global::<Open>().0.clone() {
        let reused = handle.update(cx, |_, window, cx| {
            if !ui::background() {
                window.activate_window();
            }
            view.update(cx, |this, cx| {
                if let Some(id) = connect {
                    this.select(Some(id), window, cx);
                    if this.selected == Some(id) {
                        this.connect(window, cx);
                    }
                }
            })
        });
        if matches!(reused, Ok(Ok(()))) {
            return;
        }
    }
    let opened = gpui_kit::open_window(ui::window_options("Livingstone — Connections", 860., 560., cx), cx, move |window, cx| {
        let view = cx.new(|cx| ConnectionsView::new(connect, window, cx));
        // Closing the window keeps what was typed.
        let weak = view.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.flush(window, cx));
            true
        });
        if quiet.is_zero() {
            ui::show_window(window);
        } else {
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(quiet).await;
                let _ = handle.update(cx, |_, window, _| ui::show_window(window));
            })
            .detach();
        }
        view
    });
    cx.spawn(async move |cx| {
        if let Ok((handle, view)) = opened.await {
            cx.update(|cx| {
                cx.set_global(Open(Some((handle, view.downgrade()))));
                ui::snap_when_ready(handle, "connections", cx);
            });
        }
    })
    .detach();
}

/// The saved-connections file. LIVINGSTONE_CONFIG points at another one (demos, testing).
pub fn config_store() -> ConfigStore {
    match crate::dev_var_os("LIVINGSTONE_CONFIG") {
        Some(p) => ConfigStore::at(p),
        None => ConfigStore::default_location().unwrap_or_else(|_| ConfigStore::at("livingstone.toml")),
    }
}

impl ConnectionsView {
    fn new(connect: Option<ConnectionId>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Appearance › System: follow the Mac when it turns dark or light.
        cx.observe_window_appearance(window, |_, _, cx| crate::ui::follow_system_appearance(cx)).detach();
        let store = config_store();
        let (config, status) = match store.load() {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(Status::Error(e.message))),
        };
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let order = config.connections_by_recent().iter().map(|c| c.id).collect();
        let mut this = Self {
            name: input("New Connection", window, cx),
            host: input("localhost", window, cx),
            port: input("5432", window, cx),
            user: input("postgres", window, cx),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            database: input("postgres", window, cx),
            through: Through::Direct,
            ssh_server: input("user@server, or a name from your SSH config", window, cx),
            kube_resource: input("svc/postgres", window, cx),
            kube_namespace: input("The context's own", window, cx),
            kube_context: input("The current one", window, cx),
            ssh_hosts: Vec::new(),
            kube_contexts: Vec::new(),
            start_command: cx.new(|cx| {
                // One command per line, as in a terminal: long ones scroll sideways.
                EditorState::new(window, cx).language("bash").line_number(false).soft_wrap(false).placeholder("kubectl port-forward svc/postgres {port}:5432")
            }),
            path: input("~/path/to/database.sqlite", window, cx),
            remote: false,
            store,
            config,
            selected: None,
            order,
            kind: Kind::Postgres,
            ssl: SslMode::Prefer,
            read_only: false,
            has_password: false,
            status,
            busy: false,
            attempt: None,
            attempt_gen: 0,
            list_focus: cx.focus_handle(),
            _subs: Vec::new(),
        };
        // Enter in any connection field connects.
        for input in [&this.name, &this.host, &this.port, &this.user, &this.password, &this.database, &this.path, &this.ssh_server, &this.kube_resource, &this.kube_namespace, &this.kube_context] {
            let sub = cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::PressEnter { .. } => this.connect(window, cx),
                    // A test that passed may no longer hold: drawn again to see.
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            });
            this._subs.push(sub);
        }
        // `mini:/srv/app.db`, as for scp, pasted as the file: that file on that server.
        let sub = cx.subscribe_in(&this.path, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::Change = ev
                && !crate::WEB
                && let Some((server, path)) = SqliteTarget::from_scp(&this.get(&this.path, cx))
            {
                this.set_remote(true);
                Self::set(&this.ssh_server, server, window, cx);
                Self::set(&this.path, path, window, cx);
                cx.notify();
            }
        });
        this._subs.push(sub);
        // What the SSH and Kubernetes menus offer (kubectl takes a moment).
        #[cfg(not(target_family = "wasm"))]
        cx.spawn(async move |this, cx| {
            let hosts = cx.background_spawn(async { db::ssh_hosts() }).await;
            let _ = this.update(cx, |this, _| this.ssh_hosts = hosts);
            let contexts = cx.background_spawn(async { db::kube_contexts() }).await;
            let _ = this.update(cx, |this, cx| {
                this.kube_contexts = contexts;
                cx.notify();
            });
        })
        .detach();
        // The most recently used connection is selected, with the keyboard in the list.
        let first = this.order.first().copied();
        this.load(first, window, cx);
        this.list_focus.focus(window, cx);
        // Development aid: LIVINGSTONE_AUTOCONNECT=<connection name> connects on launch
        // (the first Connections window only).
        static AUTO_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let first_window = !AUTO_DONE.swap(true, std::sync::atomic::Ordering::Relaxed);
        let auto = crate::dev_var("LIVINGSTONE_AUTOCONNECT").ok().filter(|_| first_window).and_then(|name| this.config.connections.iter().find(|c| c.name == name).map(|c| c.id));
        if let Some(id) = connect.or(auto) {
            this.load(Some(id), window, cx);
            this.connect(window, cx);
        }
        // Development aid: LIVINGSTONE_CONN_CANCEL=<ms> presses Cancel that long after opening.
        if let Some(ms) = crate::dev_var("LIVINGSTONE_CONN_CANCEL").ok().and_then(|v| v.parse::<u64>().ok()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                let _ = this.update(cx, |this, cx| this.cancel_attempt(cx));
            })
            .detach();
        }
        // Development aid: LIVINGSTONE_CONN_KEYS="+500 tab enter click@40,40 hover@40,40" types and
        // clicks in this window.
        if let Ok(keys) = crate::dev_var("LIVINGSTONE_CONN_KEYS") {
            let keys: &'static str = Box::leak(keys.into_boxed_str());
            cx.spawn_in(window, async move |_, cx| {
                for key in keys.split_whitespace() {
                    if let Some(ms) = key.strip_prefix('+').and_then(|m| m.parse::<u64>().ok()) {
                        cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                    } else if let Some((x, y)) = key.strip_prefix("hover@").and_then(|p| p.split_once(',')).and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))) {
                        let _ = cx.update(|window, cx| window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: point(px(x), px(y)), pressed_button: None, modifiers: Modifiers::default() }), cx));
                    } else if let Some((x, y)) = key.strip_prefix("click@").and_then(|p| p.split_once(',')).and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))) {
                        let _ = cx.update(|window, cx| {
                            let (position, modifiers) = (point(px(x), px(y)), Modifiers::default());
                            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
                            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false }), cx);
                            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count: 1 }), cx);
                        });
                    } else if let Ok(k) = Keystroke::parse(key) {
                        let handled = cx.update(|window, cx| window.dispatch_keystroke(k, cx)).ok();
                        crate::trace(&format!("connections key {key}: {handled:?}"));
                    }
                }
            })
            .detach();
        }
        // Development aid: LIVINGSTONE_CONN_NEW=1 shows the form for a new connection,
        // LIVINGSTONE_CONN_STATUS=<text> an error under the form.
        if crate::dev_var_os("LIVINGSTONE_CONN_NEW").is_some() {
            this.load(None, window, cx);
        }
        if let Ok(msg) = crate::dev_var("LIVINGSTONE_CONN_STATUS") {
            this.status = Some(Status::Error(msg));
        }
        this
    }

    fn set(input: &Entity<InputState>, value: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.into();
        input.update(cx, |s, cx| s.set_value(value, window, cx));
    }

    fn get(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// Switch to another connection (`None`: a new one), saving edits to this one
    /// first. Stays put if those edits can't be saved (the error shows).
    fn select(&mut self, id: Option<ConnectionId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.flush(window, cx) {
            self.load(id, window, cx);
        }
    }

    /// Fill the form from a saved connection, or empty it for a new one.
    fn load(&mut self, id: Option<ConnectionId>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = id;
        self.status = None;
        let profile = id.and_then(|id| self.config.connection(id).cloned());
        let p = profile.as_ref();
        Self::set(&self.name, p.map(|p| p.name.clone()).unwrap_or_default(), window, cx);
        Self::set(&self.password, "", window, cx);
        self.read_only = p.is_some_and(|p| p.read_only);
        match p.map(|p| &p.target) {
            Some(Target::Sqlite(t)) => {
                self.kind = Kind::Sqlite;
                self.remote = t.server.is_some();
                Self::set(&self.ssh_server, t.server.clone().unwrap_or_default(), window, cx);
                Self::set(&self.path, file_text(t), window, cx);
            }
            other => {
                self.kind = Kind::Postgres;
                let t = match other {
                    Some(Target::Postgres(t)) => Some(t),
                    _ => None,
                };
                let script = t.and_then(|t| t.start_command.clone()).unwrap_or_default();
                let reach = t.and_then(|t| t.reach.clone());
                let host = t.map(|t| t.host.clone()).unwrap_or_default();
                let port = t.map(|t| t.port.to_string()).unwrap_or_default();
                self.through = match &reach {
                    Some(db::Reach::Ssh { .. }) => Through::Ssh,
                    Some(db::Reach::Kubernetes { .. }) => Through::Kubernetes,
                    None if !script.is_empty() => Through::Script,
                    None => Through::Direct,
                };
                let (mut server, mut kube) = (String::new(), [String::new(), String::new(), String::new()]);
                match reach {
                    Some(db::Reach::Ssh { server: s }) => server = s,
                    Some(db::Reach::Kubernetes { resource, namespace, context }) => kube = [resource, namespace, context],
                    None => {}
                }
                Self::set(&self.ssh_server, server, window, cx);
                for (input, value) in [&self.kube_resource, &self.kube_namespace, &self.kube_context].into_iter().zip(kube) {
                    Self::set(input, value, window, cx);
                }
                Self::set(&self.host, host, window, cx);
                Self::set(&self.port, port, window, cx);
                Self::set(&self.user, t.map(|t| t.user.clone()).unwrap_or_default(), window, cx);
                Self::set(&self.database, t.map(|t| t.database.clone()).unwrap_or_default(), window, cx);
                self.start_command.update(cx, |s, cx| s.set_value(script, window, cx));
                self.ssl = t.map(|t| t.ssl_mode).unwrap_or_default();
                self.remote = false;
                Self::set(&self.path, "", window, cx);
            }
        }
        // Whether a password is saved: only the item's attributes are read, so no
        // Keychain prompt; still off the UI thread.
        self.has_password = false;
        if let Some(id) = id.filter(|_| self.kind == Kind::Postgres) {
            let found = cx.background_spawn(async move { Keychain::has(id) });
            cx.spawn_in(window, async move |this, cx| {
                let has = found.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.selected == Some(id) {
                        this.has_password = has;
                        this.password_placeholder(window, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.password_placeholder(window, cx);
        cx.notify();
    }

    fn password_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match (self.selected, self.has_password) {
            (_, true) => "Saved in Keychain",
            (Some(_), false) => "None saved",
            (None, false) => "Optional",
        };
        self.password.update(cx, |s, cx| s.set_placeholder(text, window, cx));
    }

    /// What the form says to go through.
    fn reach(&self, cx: &App) -> std::result::Result<Option<db::Reach>, String> {
        let reach = match self.through {
            Through::Direct | Through::Script => return Ok(None),
            Through::Ssh => db::Reach::Ssh { server: self.get(&self.ssh_server, cx) },
            Through::Kubernetes => db::Reach::Kubernetes {
                resource: self.get(&self.kube_resource, cx),
                namespace: self.get(&self.kube_namespace, cx),
                context: self.get(&self.kube_context, cx),
            },
        };
        // Whether a command can be made of it, before it is saved.
        reach.command("localhost", 5432, 1).map(|_| Some(reach))
    }

    /// The form as a profile, validated.
    fn profile(&self, cx: &App) -> std::result::Result<ConnectionProfile, String> {
        let target = match self.kind {
            Kind::Postgres => {
                let port = self.get(&self.port, cx);
                Target::Postgres(PgTarget {
                    host: Some(self.get(&self.host, cx)).filter(|s| !s.is_empty()).unwrap_or_else(|| "localhost".into()),
                    port: if port.is_empty() { 5432 } else { port.parse().map_err(|_| format!("Port {port:?} is not a number"))? },
                    user: Some(self.get(&self.user, cx)).filter(|s| !s.is_empty()).unwrap_or_else(|| "postgres".into()),
                    database: Some(self.get(&self.database, cx)).filter(|s| !s.is_empty()).unwrap_or_else(|| "postgres".into()),
                    ssl_mode: self.ssl,
                    reach: self.reach(cx)?,
                    start_command: Some(self.start_command.read(cx).value().trim().to_owned()).filter(|s| self.through == Through::Script && !s.is_empty()),
                })
            }
            Kind::Sqlite => {
                let path = self.get(&self.path, cx);
                if self.remote {
                    let server = self.get(&self.ssh_server, cx);
                    // Whether a command can be made of it, before it is saved.
                    db::Reach::Ssh { server: server.clone() }.command("localhost", 1, 1)?;
                    if path.is_empty() {
                        return Err(format!("The path of the database on {server} is missing"));
                    }
                    Target::Sqlite(SqliteTarget { path: path.into(), server: Some(server) })
                } else if path.is_empty() {
                    return Err("Choose a database file".into());
                } else {
                    Target::Sqlite(SqliteTarget { path: untilde(&path), server: None })
                }
            }
        };
        let default_name = match &target {
            Target::Postgres(t) => match &t.reach {
                Some(db::Reach::Kubernetes { resource, .. }) => format!("{}@{resource}", t.database),
                Some(db::Reach::Ssh { server }) if t.host == "localhost" => format!("{}@{server}", t.database),
                _ => format!("{}@{}", t.database, t.host),
            },
            Target::Sqlite(t) => t.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "SQLite".into()),
        };
        Ok(ConnectionProfile {
            id: self.selected.unwrap_or_default(),
            name: Some(self.get(&self.name, cx)).filter(|s| !s.is_empty()).unwrap_or(default_name),
            read_only: self.read_only,
            last_used: self.selected.and_then(|id| self.config.connection(id)).and_then(|c| c.last_used),
            agents: self.selected.and_then(|id| self.config.connection(id)).is_some_and(|c| c.agents),
            target,
        })
    }

    fn typed_password(&self, cx: &App) -> Option<Password> {
        let typed = self.password.read(cx).value().to_string();
        (!typed.is_empty()).then(|| Password::new(typed))
    }

    fn password_source(&self, profile: &ConnectionProfile, typed: Option<Password>) -> PasswordSource {
        match typed {
            Some(p) => PasswordSource::Given(p),
            None if self.config.connection(profile.id).is_some() => PasswordSource::Stored(Arc::new(Keychain)),
            None => PasswordSource::None,
        }
    }

    /// The form differs from what's saved. A new connection counts once something
    /// is typed into it (or read-only ticked); picking a type alone doesn't.
    fn dirty(&self, cx: &App) -> bool {
        if self.typed_password(cx).is_some() {
            return true;
        }
        match self.selected {
            Some(id) => match self.config.connection(id) {
                Some(saved) => self.profile(cx).map_or(true, |p| &p != saved),
                None => false,
            },
            None => {
                self.read_only
                    || [&self.name, &self.host, &self.port, &self.user, &self.database, &self.path, &self.ssh_server, &self.kube_resource, &self.kube_namespace, &self.kube_context].iter().any(|i| !self.get(i, cx).is_empty())
            }
        }
    }

    /// Save edits, if there are any. False when they can't be saved (the error shows).
    fn flush(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        !self.dirty(cx) || self.save(window, cx).is_some()
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.store.save(&self.config) {
            self.status = Some(Status::Error(e.message));
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<ConnectionProfile> {
        let profile = match self.profile(cx) {
            Ok(p) => p,
            Err(msg) => {
                self.status = Some(Status::Error(msg));
                cx.notify();
                return None;
            }
        };
        if let Some(typed) = self.typed_password(cx)
            && matches!(profile.target, Target::Postgres(_))
        {
            let id = profile.id;
            // Keychain writes can block on a system prompt: keep them off the UI thread.
            cx.background_spawn(async move { Keychain.set(id, &typed) }).detach();
            self.has_password = true;
        }
        Self::set(&self.password, "", window, cx);
        if !self.order.contains(&profile.id) {
            self.order.insert(0, profile.id);
        }
        self.config.upsert_connection(profile.clone());
        self.selected = Some(profile.id);
        self.password_placeholder(window, cx);
        self.persist(cx);
        Some(profile)
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let profile = match self.profile(cx) {
            Ok(p) => p,
            Err(msg) => {
                self.status = Some(Status::Error(msg));
                return cx.notify();
            }
        };
        let password = self.password.read(cx).value();
        let source = self.password_source(&profile, self.typed_password(cx));
        let target = profile.target.clone();
        self.busy = true;
        self.status = Some(Status::Working("Testing…".into()));
        cx.notify();
        let connecting = db::connect(&profile, source);
        self.attempt = Some(connecting.abort_handle());
        let generation = self.attempt_gen;
        cx.spawn(async move |this, cx| {
            // Connect, read the server's version and latency, disconnect.
            let r = connecting.await.map(|session| session.info().server.clone());
            let _ = this.update(cx, |this, cx| {
                if this.attempt_gen != generation {
                    return; // cancelled
                }
                this.attempt = None;
                this.busy = false;
                this.status = Some(match r {
                    Ok(info) => {
                        let what = match &target {
                            Target::Sqlite(t) => t.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
                            Target::Postgres(t) => format!("{} on {}", t.database, t.host),
                        };
                        Status::Passed(format!("Test passed · {what} · {} · {:.0} ms", info.version, info.latency.as_secs_f64() * 1000.), Box::new(target), password)
                    }
                    Err(e) => Status::Error(e.message),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // Saving clears the password field, so take what was typed first.
        let typed = self.typed_password(cx);
        let Some(profile) = self.save(window, cx) else { return };
        let source = self.password_source(&profile, typed);
        self.busy = true;
        let tunneled = matches!(&profile.target, Target::Postgres(t) if t.reach.is_some() || t.start_command.is_some());
        self.status = Some(Status::Working(if tunneled {
            format!("Opening the tunnel, then connecting to {}…", profile.name)
        } else {
            format!("Connecting to {}…", profile.name)
        }));
        cx.notify();
        let connecting = db::connect(&profile, source);
        self.attempt = Some(connecting.abort_handle());
        let generation = self.attempt_gen;
        cx.spawn_in(window, async move |this, cx| {
            let r = connecting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.attempt_gen != generation {
                    return; // cancelled: a session that arrives anyway is dropped here
                }
                this.attempt = None;
                this.busy = false;
                match r {
                    Ok(session) => {
                        crate::trace("connected");
                        this.status = None;
                        let now = db::time::SystemTime::now().duration_since(db::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                        this.config.mark_used(profile.id, now);
                        this.persist(cx);
                        ui::set_pref_text(REOPEN, profile.id.0.to_string(), cx);
                        crate::workspace::open(session, profile, cx);
                        // Its job is done; Disconnect or ⇧⌘O brings it back.
                        window.remove_window();
                        crate::trace("connections window closed");
                    }
                    Err(e) => this.status = Some(Status::Error(e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop connecting (or testing): a stalled start command is stopped, and a
    /// connection that still comes through is closed at once.
    fn cancel_attempt(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            return;
        }
        if let Some(abort) = self.attempt.take() {
            abort.abort();
        }
        self.attempt_gen += 1;
        self.busy = false;
        self.status = Some(Status::Error("Cancelled".into()));
        cx.notify();
    }

    /// A copy of a saved connection (password too), placed under it and selected so
    /// it can be changed, say to another database on the same server.
    fn duplicate(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.flush(window, cx) {
            return;
        }
        let Some(original) = self.config.connection(id).cloned() else { return };
        let names: Vec<&str> = self.config.connections.iter().map(|c| c.name.as_str()).collect();
        let copy = ConnectionProfile { id: ConnectionId::new(), name: copy_name(&original.name, &names), last_used: None, ..original };
        let new_id = copy.id;
        let at = self.order.iter().position(|i| *i == id).map_or(0, |i| i + 1);
        self.order.insert(at, new_id);
        self.config.upsert_connection(copy);
        self.persist(cx);
        // The keychain may be slow or ask for permission: off the UI thread.
        cx.background_spawn(async move {
            if let Ok(Some(password)) = Keychain.get(id) {
                let _ = Keychain.set(new_id, &password);
            }
        })
        .detach();
        self.load(Some(new_id), window, cx);
    }

    /// Ask, then delete: the connection and its Keychain password go for good.
    fn confirm_delete(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.config.connection(id) else { return };
        let message = format!("Delete “{}”?", c.name);
        let detail = match c.target {
            Target::Postgres(_) => "Its saved password is removed from the Keychain too.",
            Target::Sqlite(_) => "The database file itself is not touched.",
        };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &["Delete", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| this.delete(id, window, cx));
            }
        })
        .detach();
    }

    fn delete(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        // The row below takes its place (or the one above, at the bottom).
        let at = self.order.iter().position(|i| *i == id);
        self.order.retain(|i| *i != id);
        self.config.remove_connection(id);
        cx.background_spawn(async move { Keychain.delete(id) }).detach();
        self.persist(cx);
        if self.selected == Some(id) {
            let next = at.and_then(|at| self.order.get(at.min(self.order.len().saturating_sub(1)))).copied();
            self.load(next, window, cx);
        }
    }

    fn forget_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        cx.background_spawn(async move { Keychain.delete(id) }).detach();
        self.has_password = false;
        self.password_placeholder(window, cx);
        cx.notify();
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Open".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    Self::set(&this.path, tilde(&path), window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// A database file dropped on the window: select its connection, or make one.
    fn drop_file(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = paths.paths().iter().find(|p| p.is_file()).cloned() else { return };
        let existing = self.config.connections.iter().find(|c| matches!(&c.target, Target::Sqlite(t) if t.path == path && t.server.is_none())).map(|c| c.id);
        if let Some(id) = existing {
            return self.select(Some(id), window, cx);
        }
        if !self.flush(window, cx) {
            return;
        }
        let name = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "SQLite".into());
        let profile = ConnectionProfile { id: ConnectionId::new(), name, read_only: false, last_used: None, agents: false, target: Target::Sqlite(SqliteTarget { path, server: None }) };
        let id = profile.id;
        self.order.insert(0, id);
        self.config.upsert_connection(profile);
        self.persist(cx);
        self.load(Some(id), window, cx);
    }

    /// Move the selection up (-1) or down (+1) the list.
    fn move_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.order.is_empty() {
            return;
        }
        let current = self.selected.and_then(|id| self.order.iter().position(|i| *i == id));
        let next = match current {
            Some(i) => (i as isize + delta).clamp(0, self.order.len() as isize - 1) as usize,
            None => 0,
        };
        self.select(Some(self.order[next]), window, cx);
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        // The selected one in the accent, as the table list has it.
        let (accent, accent_fg): (Hsla, Hsla) = (theme.primary, theme.primary_foreground);
        let new = self.selected.is_none();
        v_flex()
            .w(px(260.))
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .id("conn-list")
                    .track_focus(&self.list_focus)
                    .key_context("ConnectionList")
                    .on_action(cx.listener(|this, _: &SelectPrevConnection, window, cx| this.move_selection(-1, window, cx)))
                    .on_action(cx.listener(|this, _: &SelectNextConnection, window, cx| this.move_selection(1, window, cx)))
                    .on_action(cx.listener(|this, _: &ConnectSelected, window, cx| this.connect(window, cx)))
                    .on_action(cx.listener(|this, _: &DeleteConnection, window, cx| {
                        if let Some(id) = this.selected {
                            this.confirm_delete(id, window, cx);
                        }
                    }))
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .gap_0p5()
                    // The one being made, so it shows what the form is about.
                    .when(new, |l| {
                        l.child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .gap_2p5()
                                .rounded(ui::RADIUS)
                                .bg(accent)
                                .text_color(accent_fg)
                                .child(Icon::empty().path("icons/plus.svg").size_4())
                                .child(
                                    v_flex()
                                        .child(div().font_weight(FontWeight::MEDIUM).child("New Connection"))
                                        .child(div().text_xs().opacity(0.8).child(if self.kind == Kind::Postgres { "PostgreSQL" } else { "SQLite" })),
                                ),
                        )
                    })
                    .children(self.order.iter().filter_map(|id| self.config.connection(*id)).map(|c| {
                        let id = c.id;
                        let on = self.selected == Some(id);
                        let dim = if on { accent_fg.opacity(0.8) } else { muted };
                        // SQLite: the file name here, the full path in the tooltip.
                        let full = match &c.target {
                            Target::Sqlite(t) => Some(SharedString::from(file_location(t))),
                            Target::Postgres(_) => None,
                        };
                        let icon = match c.target {
                            Target::Postgres(_) => crate::assets::DATABASE_ICON,
                            Target::Sqlite(_) => "icons/file.svg",
                        };
                        let view = cx.entity().downgrade();
                        let focus = self.list_focus.clone();
                        h_flex()
                            .id(SharedString::from(format!("conn-{}", c.id.0)))
                            .px_2p5()
                            .py_1p5()
                            .gap_2p5()
                            .rounded(ui::RADIUS)
                            .cursor_pointer()
                            .when(on, |d| d.bg(accent).text_color(accent_fg))
                            .when(!on, |d| d.hover(|s| s.bg(hover)))
                            .child(Icon::empty().path(icon).size_4().text_color(dim))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(c.name.clone()))
                                    .child(div().text_xs().text_color(dim).truncate().child(subtitle(&c.target))),
                            )
                            .when(c.read_only, |d| {
                                d.child(div().id(SharedString::from(format!("ro-{}", c.id.0))).child(Icon::empty().path(crate::assets::LOCK_ICON).size_3p5().text_color(dim)).tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Read-only").build(window, cx)))
                            })
                            .when_some(full, |d, full| d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)))
                            // Click selects; double-click connects.
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.select(Some(id), window, cx);
                                this.list_focus.focus(window, cx);
                                if ev.click_count() >= 2 && this.selected == Some(id) {
                                    this.connect(window, cx);
                                }
                            }))
                            .mac_menu(move |_, _| {
                                let (dup, del) = (view.clone(), view.clone());
                                Menu::new()
                                    .item("Duplicate", move |window, cx| {
                                        let _ = dup.update(cx, |this, cx| this.duplicate(id, window, cx));
                                    })
                                    .separator()
                                    .item("Delete…", move |window, cx| {
                                        let _ = del.update(cx, |this, cx| this.confirm_delete(id, window, cx));
                                    })
                                    .shortcut_of(DeleteConnection)
                                    .target(focus.clone())
                            })
                    })),
            )
            // Add and remove under the list, as macOS has them.
            .child(
                h_flex()
                    .flex_none()
                    .h(px(FOOTER_H))
                    .px_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("new-conn")
                            .small()
                            .ghost()
                            .icon(Icon::empty().path("icons/plus.svg"))
                            .tooltip_with_action("New connection", &NewConnection, Some("Connections"))
                            .on_click(cx.listener(|this, _, window, cx| this.select(None, window, cx))),
                    )
                    .child(
                        Button::new("delete")
                            .small()
                            .ghost()
                            .icon(Icon::empty().path("icons/minus.svg"))
                            .disabled(new)
                            .tooltip_with_action("Delete connection…", &DeleteConnection, Some("ConnectionList"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(id) = this.selected {
                                    this.confirm_delete(id, window, cx);
                                }
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("star")
                            .small()
                            .ghost()
                            .icon(Icon::empty().path("icons/star.svg"))
                            .tooltip("Star Livingstone on GitHub")
                            .on_click(|_, _, cx| crate::feedback::star(cx)),
                    )
                    .child(
                        ui::appearance_button(cx),
                    ),
            )
    }

    /// SQLite on this Mac or on a server. A server's database is often in use, so it is
    /// read-only until that is turned off.
    fn set_remote(&mut self, remote: bool) {
        self.read_only |= remote && !self.remote;
        self.remote = remote;
    }

    fn label(text: &'static str, cx: &App) -> Div {
        div().text_xs().text_color(cx.theme().muted_foreground).child(text)
    }

    fn field(label: &'static str, input: &Entity<InputState>, cx: &App) -> Div {
        v_flex().gap_1().w_full().child(Self::label(label, cx)).child(Input::new(input).small())
    }

    /// A field with a menu of what it could be, beside it.
    fn field_with_menu(label: &'static str, input: &Entity<InputState>, id: &'static str, choices: &[String], cx: &App) -> Div {
        let (target, list) = (input.clone(), choices.to_vec());
        v_flex().flex_1().min_w_0().gap_1().child(Self::label(label, cx)).child(
            h_flex().gap_1().child(div().flex_1().min_w_0().child(Input::new(input).small())).when(!choices.is_empty(), |h| {
                h.child(Button::new(id).small().outline().icon(Icon::empty().path("icons/chevron-down.svg")).on_click(move |ev: &ClickEvent, window, cx| {
                    let current = target.read(cx).value().trim().to_owned();
                    let mut menu = Menu::new();
                    for name in &list {
                        let (target, value) = (target.clone(), name.clone());
                        menu = menu
                            .item(name.clone(), move |window, cx| {
                                let value = value.clone();
                                target.update(cx, |s, cx| s.set_value(value, window, cx));
                            })
                            .checked(*name == current);
                    }
                    let at = ev.position();
                    window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
                }))
            }),
        )
    }

    /// Directly, or through SSH or Kubernetes, and what that needs to know.
    fn render_through(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut ways = vec![(Through::Direct, "Directly"), (Through::Ssh, "SSH"), (Through::Kubernetes, "Kubernetes")];
        if !self.start_command.read(cx).value().trim().is_empty() || self.through == Through::Script {
            ways.push((Through::Script, "Script"));
        }
        let at = ways.iter().position(|(w, _)| *w == self.through).unwrap_or(0);
        let names: Vec<&'static str> = ways.iter().map(|(_, l)| *l).collect();
        let kinds: Vec<Through> = ways.iter().map(|(w, _)| *w).collect();
        let port = || div().w(px(90.)).child(Self::field("Port", &self.port, cx));
        let host = |label| div().flex_1().child(Self::field(label, &self.host, cx));
        v_flex()
            .gap_3()
            .child(
                v_flex().gap_1().items_start().child(Self::label("Connect", cx)).child(
                    ui::small_switcher("through", &names, at, false, cx.listener(move |this, ix: &usize, _, cx| {
                        this.through = kinds[*ix];
                        cx.notify();
                    }), cx),
                ),
            )
            .map(|f| match self.through {
                Through::Direct => f.child(h_flex().gap_3().child(host("Host")).child(port())),
                Through::Ssh => f
                    .child(h_flex().child(Self::field_with_menu("SSH server", &self.ssh_server, "ssh-hosts", &self.ssh_hosts, cx)))
                    .child(h_flex().gap_3().child(host("Host, as the SSH server sees it")).child(port())),
                Through::Kubernetes => f
                    .child(h_flex().gap_3().child(div().flex_1().child(Self::field("Service or pod", &self.kube_resource, cx))).child(port()))
                    .child(
                        h_flex()
                            .gap_3()
                            .child(div().flex_1().child(Self::field("Namespace", &self.kube_namespace, cx)))
                            .child(Self::field_with_menu("Context", &self.kube_context, "kube-contexts", &self.kube_contexts, cx)),
                    ),
                Through::Script => f.child(h_flex().gap_3().child(host("Host")).child(port())).child(
                    v_flex()
                        .gap_1()
                        .child(Self::label("Connection script", cx))
                        .child(
                            div()
                                .h(px(84.))
                                .rounded(ui::RADIUS)
                                .border_1()
                                .border_color(cx.theme().input)
                                .overflow_hidden()
                                .child(Editor::new(&self.start_command).h_full().bordered(false).text_xs()),
                        )
                        .child(div().text_xs().text_color(muted).child("Runs before connecting. {port} is a free local port. New connections use SSH or Kubernetes instead.")),
                ),
            })
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, ok, bad, hover) = (theme.border, theme.muted_foreground, theme.success, theme.danger, theme.list_hover);
        let new = self.selected.is_none();
        let pg = self.kind == Kind::Postgres;
        let kind_name = if pg { "PostgreSQL" } else { "SQLite" };
        v_flex()
            .flex_1()
            .h_full()
            .child(
                div().id("form").flex_1().overflow_y_scroll().p_5().child(
                    v_flex()
                        .w_full()
                        .max_w(px(FORM_MAX_W))
                        .gap_3()
                        // The name is the heading, edited in place.
                        .child(
                            v_flex()
                                .child(
                                    div().ml(px(-6.)).rounded(ui::RADIUS).hover(|s| s.bg(hover)).child(
                                        Input::new(&self.name).appearance(false).text_lg().font_weight(FontWeight::SEMIBOLD).h(px(30.)).px_1p5(),
                                    ),
                                )
                                .when(!new, |d| d.child(div().text_xs().text_color(muted).child(kind_name))),
                        )
                        // The type is only chosen for a new connection.
                        .when(new, |f| {
                            f.child(
                                v_flex().gap_1().items_start().child(Self::label("Type", cx)).child(
                                    ui::small_switcher("kind", &["PostgreSQL", "SQLite"], if pg { 0 } else { 1 }, false, cx.listener(|this, ix: &usize, _, cx| {
                                            this.kind = if *ix == 0 { Kind::Postgres } else { Kind::Sqlite };
                                            cx.notify();
                                        }), cx),
                                ),
                            )
                        })
                        .when(pg, |f| {
                            let password_label = h_flex()
                                .justify_between()
                                .child(Self::label("Password", cx))
                                .when(self.has_password, |d| {
                                    d.child(
                                        div()
                                            .id("forget")
                                            .text_xs()
                                            .text_color(muted)
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(bad))
                                            .child("Forget")
                                            .on_click(cx.listener(|this, _, window, cx| this.forget_password(window, cx))),
                                    )
                                });
                            f.child(self.render_through(cx))
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child(div().flex_1().child(Self::field("User", &self.user, cx)))
                                        .child(v_flex().flex_1().gap_1().child(password_label).child(Input::new(&self.password).small())),
                                )
                                .child(
                                    h_flex().gap_3().items_end().child(div().flex_1().child(Self::field("Database", &self.database, cx))).child(
                                        v_flex().gap_1().child(Self::label("SSL", cx)).child(
                                            ui::small_switcher("ssl", &["Off", "Prefer", "Require"], match self.ssl {
                                                    SslMode::Disable => 0,
                                                    SslMode::Prefer => 1,
                                                    SslMode::Require => 2,
                                                }, false, cx.listener(|this, ix: &usize, _, cx| {
                                                    this.ssl = [SslMode::Disable, SslMode::Prefer, SslMode::Require][*ix];
                                                    cx.notify();
                                                }), cx),
                                        ),
                                    ),
                                )
                        })
                        .when(!pg, |f| {
                            // The browser has no ssh.
                            f.when(!crate::WEB, |f| {
                                f.child(v_flex().gap_1().items_start().child(Self::label("Connect", cx)).child(h_flex().gap_1().child(ui::small_switcher(
                                    "file-on",
                                    &["Local", "SSH"],
                                    usize::from(self.remote),
                                    false,
                                    cx.listener(|this, ix: &usize, _, cx| {
                                        this.set_remote(*ix == 1);
                                        cx.notify();
                                    }),
                                    cx,
                                )).when(self.remote, |h| h.child(server_help()))))
                            })
                            .map(|f| {
                                if self.remote {
                                    f.child(h_flex().child(Self::field_with_menu("SSH server", &self.ssh_server, "ssh-hosts", &self.ssh_hosts, cx)))
                                        .child(Self::field("Database file on the server", &self.path, cx))
                                } else {
                                    f.child(
                                        h_flex()
                                            .gap_2()
                                            .items_end()
                                            .child(div().flex_1().child(Self::field("Database file", &self.path, cx)))
                                            .child(Button::new("choose").small().label("Choose…").on_click(cx.listener(|this, _, window, cx| this.choose_file(window, cx)))),
                                    )
                                }
                            })
                        })
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    Checkbox::new("read-only")
                                        .label("Read-only")
                                        .checked(self.read_only)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.read_only = *checked;
                                            cx.notify();
                                        })),
                                )
                                // Lined up with the label, past the box.
                                .child(div().pl(px(24.)).text_xs().text_color(muted).child(if !pg && self.remote { "When on, nothing is written to the database on the server." } else { "When on, the database itself refuses any change." })),
                        )
                        // Results and errors, wrapped in full.
                        .children(self.status.as_ref().map(|status| {
                            let stale = "The details have changed since the test.".to_string();
                            let (color, text) = match status {
                                Status::Working(t) => (muted, t),
                                Status::Passed(t, target, password) if *password == self.password.read(cx).value() && self.profile(cx).is_ok_and(|p| p.target == **target) => (ok, t),
                                Status::Passed(..) => (muted, &stale),
                                Status::Error(t) => (bad, t),
                            };
                            div()
                                .px_3()
                                .py_2()
                                .rounded(ui::RADIUS)
                                .text_xs()
                                .text_color(color)
                                .when(matches!(status, Status::Error(_)), |d| d.bg(bad.opacity(0.08)))
                                .when(color == ok, |d| d.bg(ok.opacity(0.08)))
                                .child(text.clone())
                        })),
                ),
            )
            .child(
                h_flex().flex_none().h(px(FOOTER_H)).px_5().border_t_1().border_color(border).child(
                    h_flex()
                        .w_full()
                        .max_w(px(FORM_MAX_W))
                        .gap_2()
                        .child(div().flex_1())
                        .child(if self.busy {
                            Button::new("cancel")
                                .small()
                                .outline()
                                .label("Cancel")
                                .tooltip_with_action("Stop connecting", &CancelQuery, None)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_attempt(cx)))
                        } else {
                            Button::new("test")
                                .small()
                                .outline()
                                .label("Test")
                                .tooltip_with_action("Test Connection", &TestConnection, Some("Connections"))
                                .on_click(cx.listener(|this, _, _, cx| this.test(cx)))
                        })
                        .child(Button::new("connect").small().primary().label("Connect").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.connect(window, cx)))),
                ),
            )
    }
}

impl Render for ConnectionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::trace_once("connections window: first render");
        let drop_bg = cx.theme().drop_target;
        h_flex()
            .id("connections")
            .key_context("Connections")
            .size_full()
            // ⌘W closes the window, keeping what was typed (as its close button does).
            .on_action(cx.listener(|this, _: &crate::CloseTab, window, cx| {
                this.flush(window, cx);
                window.remove_window();
            }))
            .on_action(cx.listener(|this, _: &Commit, window, cx| {
                this.save(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewConnection, window, cx| this.select(None, window, cx)))
            .on_action(cx.listener(|this, _: &TestConnection, _, cx| this.test(cx)))
            // ⌘. stops connecting, as it stops a running query.
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| this.cancel_attempt(cx)))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.drop_file(paths, window, cx)))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(self.render_list(cx))
            .child(self.render_form(cx))
            .children(crate::mac_menu::overlay(window, cx))
    }
}

/// A Postgres connection's second line: the database first, since that's what tells
/// two connections to one server apart; the port only when it isn't the default.
/// SQLite: the file name.
fn subtitle(target: &Target) -> String {
    match target {
        Target::Postgres(PgTarget { reach: Some(db::Reach::Ssh { server }), database, .. }) => format!("{database} · through {server}"),
        Target::Postgres(PgTarget { reach: Some(db::Reach::Kubernetes { resource, .. }), database, .. }) => format!("{database} · {resource}"),
        Target::Postgres(t) if t.port == 5432 => format!("{} · {}", t.database, t.host),
        Target::Postgres(t) => format!("{} · {}:{}", t.database, t.host, t.port),
        Target::Sqlite(t) => {
            let file = t.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| t.path.display().to_string());
            match &t.server {
                Some(server) => format!("{file} · {server}"),
                None => file,
            }
        }
    }
}

/// An ⓘ that says how SQLite on a server works.
fn server_help() -> impl IntoElement {
    let parts: [(&str, &[&str]); 3] = [
        (
            "How it works",
            &[
                "You work in the real database, through sqlite3 on the server. Rows come as you scroll, and nothing is copied to your Mac.",
                "If someone else changed the same cells, ⌘S asks first.",
            ],
        ),
        ("Tips", &["Paste server:/path/to.db to fill in both fields.", "An open transaction keeps other programs from writing."]),
        ("Limits", &["The server needs sqlite3, from 2020 or later."]),
    ];
    div().id("server-help").p_1().child(Icon::empty().path("icons/info.svg").size_3p5().opacity(0.6)).tooltip(move |window, cx| {
        gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
            v_flex().w(px(300.)).py_1().gap_2().text_xs().children(parts.iter().map(|(title, lines)| {
                v_flex().gap_0p5().child(div().font_weight(FontWeight::SEMIBOLD).child(*title)).children(lines.iter().map(|l| div().whitespace_normal().opacity(0.75).child(*l)))
            }))
        })
        .build(window, cx)
    })
}

/// The path as the form has it: a server's as it is.
fn file_text(t: &SqliteTarget) -> String {
    if t.server.is_some() { t.path.display().to_string() } else { tilde(&t.path) }
}

/// Where a SQLite file is: its path, or `mini:/srv/app.db` for one on a server.
pub fn file_location(t: &SqliteTarget) -> String {
    match &t.server {
        Some(server) => format!("{server}:{}", file_text(t)),
        None => file_text(t),
    }
}

/// A path for display, with the home folder as `~`.
fn tilde(path: &std::path::Path) -> String {
    tilde_in(path, std::env::var_os("HOME").map(PathBuf::from).as_deref())
}

fn tilde_in(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The reverse of [`tilde`].
fn untilde(text: &str) -> PathBuf {
    untilde_in(text, std::env::var_os("HOME").map(PathBuf::from).as_deref())
}

fn untilde_in(text: &str, home: Option<&std::path::Path>) -> PathBuf {
    match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if text == "~" => home.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(text)),
        _ => PathBuf::from(text),
    }
}

#[cfg(test)]
mod path_tests {
    use super::{PathBuf, PgTarget, SqliteTarget, SslMode, Target, file_location, subtitle, tilde_in, untilde_in};

    #[test]
    fn home_shows_as_tilde_and_back() {
        let home = std::path::Path::new("/Users/me");
        assert_eq!(tilde_in(std::path::Path::new("/Users/me/db/a.sqlite"), Some(home)), "~/db/a.sqlite");
        assert_eq!(tilde_in(std::path::Path::new("/tmp/a.sqlite"), Some(home)), "/tmp/a.sqlite");
        assert_eq!(untilde_in("~/db/a.sqlite", Some(home)), PathBuf::from("/Users/me/db/a.sqlite"));
        assert_eq!(untilde_in("/tmp/a.sqlite", Some(home)), PathBuf::from("/tmp/a.sqlite"));
        // Not the home folder, just a name that starts the same.
        assert_eq!(tilde_in(std::path::Path::new("/Users/meg/a"), Some(home)), "/Users/meg/a");
    }

    #[test]
    fn subtitle_leads_with_the_database() {
        let pg = |port| Target::Postgres(PgTarget { host: "db.example.com".into(), port, user: "u".into(), database: "shop".into(), ssl_mode: SslMode::Prefer, reach: None, start_command: None });
        assert_eq!(subtitle(&pg(5432)), "shop · db.example.com");
        assert_eq!(subtitle(&pg(6543)), "shop · db.example.com:6543");
        let file = |server: Option<&str>| SqliteTarget { path: "/srv/app.db".into(), server: server.map(Into::into) };
        assert_eq!(subtitle(&Target::Sqlite(file(None))), "app.db");
        assert_eq!(subtitle(&Target::Sqlite(file(Some("mini")))), "app.db · mini");
        assert_eq!(file_location(&file(Some("mini"))), "mini:/srv/app.db");
    }
}

/// "shop copy", or "shop copy 2" (3, …) when that name is taken. Pure.
fn copy_name(name: &str, taken: &[&str]) -> String {
    let base = format!("{name} copy");
    if !taken.contains(&base.as_str()) {
        return base;
    }
    (2..).map(|n| format!("{base} {n}")).find(|c| !taken.contains(&c.as_str())).unwrap_or(base)
}

#[cfg(test)]
mod copy_name_tests {
    use super::copy_name;

    #[test]
    fn copies_get_a_free_name() {
        assert_eq!(copy_name("shop", &["shop"]), "shop copy");
        assert_eq!(copy_name("shop", &["shop", "shop copy"]), "shop copy 2");
        assert_eq!(copy_name("shop", &["shop", "shop copy", "shop copy 2"]), "shop copy 3");
    }
}
