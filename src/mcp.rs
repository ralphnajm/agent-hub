//! The app's MCP servers at work (`ar_store::mcp` holds the list): the
//! values of their environment variables and headers, kept in the system's
//! keyring (or, without one, a file only the user reads); what each session
//! is started with; and the servers of the agents' own files, which come in
//! only when the user imports them (from Settings or setup, choosing which),
//! Settings saying how many are new. The app never writes the agents' files.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use std::sync::Arc;

use gpui::{App, AppContext as _, Entity, Global, Task};

use ar_agents::{AgentKind, AppTool, StartOptions, ToolContent};
use ar_data::{Actor, Hub};
use ar_store::mcp::{self as store, Health, McpAction, McpServer, Own, Secrets, Signed, Tokens, Transport};
use ar_store::settings;
use ar_tools::gateway::{Answered, Owner, Pool, PoolServer};
use serde_json::Value;

use crate::{agents, clock, data, keyring};

/// Set to `file` to keep the values in the file even where there's a keyring
/// (a headless run, where a keyring would ask to be unlocked).
pub const KEEP_IN: &str = "AGENT_HUB_SECRETS";
/// How long starting up waits for the keyring before going on without it.
const KEYRING_WAIT: Duration = Duration::from_secs(3);
/// The keyring's entry holding every server's values.
const KEYRING: keyring::Item =
    keyring::Item { label: "Agent Hub: MCP servers", kind: "mcp-secrets", url: "agent-hub://mcp-servers" };

/// The keyring's entry holding the user's sign-ins to the servers (their tokens).
const TOKENS_KEYRING: keyring::Item =
    keyring::Item { label: "Agent Hub: MCP sign-ins", kind: "mcp-tokens", url: "agent-hub://mcp-tokens" };

/// Where the values are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kept {
    /// Not read yet: the keyring hasn't answered.
    #[default]
    Unread,
    Keyring,
    /// A file only the user reads, without a keyring.
    File,
}

#[derive(Default)]
struct State {
    secrets: Secrets,
    kept: Kept,
    /// The user's sign-ins, kept as the values are, in an entry of their own.
    tokens: Tokens,
    tokens_kept: Kept,
    /// One refresh of a server's token at a time: a refresh token isn't spent twice.
    refreshing: BTreeMap<String, Arc<Mutex<()>>>,
    /// The servers in the agents' own files that aren't the app's yet.
    found: Vec<Own>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

/// Tells the app's main thread that the tokens changed and are to be kept
/// (the threads that refresh them have no window to keep them through).
static TOKENS_CHANGED: LazyLock<Mutex<Option<async_channel::Sender<()>>>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Told when the values, where they're kept or the servers found change.
pub struct Changed;

struct Notifier(Entity<Changed>);

impl Global for Notifier {}

/// What to observe to hear of [`Changed`].
pub fn changes(cx: &mut App) -> Entity<Changed> {
    if let Some(notifier) = cx.try_global::<Notifier>() {
        return notifier.0.clone();
    }
    let entity = cx.new(|_| Changed);
    cx.set_global(Notifier(entity.clone()));
    entity
}

fn changed(cx: &mut App) {
    changes(cx).update(cx, |_, cx| cx.notify());
}

/// The file the values are in without a keyring.
fn secrets_file() -> PathBuf {
    settings::data_dir().join("mcp-secrets.json")
}

/// Where the app writes what only lasts while it runs: each session's MCP configuration.
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map_or_else(|| settings::state_dir().join("run"), |dir| dir.join("agent-hub"))
}

/// Where the values are kept, for the settings to say.
pub fn kept() -> Kept {
    state().kept
}

/// The names of `server`'s environment variables or headers that have a value.
pub fn valued(server: &str) -> Vec<String> {
    state().secrets.of(server).map_or_default(|values| values.keys().cloned().collect())
}

/// How many servers of the agents' own files are new: neither offered before nor in `servers`.
pub fn found_new(servers: &[McpServer]) -> usize {
    let state = state();
    let new = state.found.iter().filter(|own| !store::reserved(&own.found.name) && !store::listed(own, servers));
    new.map(Own::key).collect::<std::collections::BTreeSet<_>>().len()
}

/// The one of `servers` that is the user's own Chrome, which Settings shows as an integration instead of in the
/// list: the first added, should there be more.
pub fn browser(servers: &[McpServer]) -> Option<&McpServer> {
    let is = |server: &&McpServer| match &server.transport {
        Transport::Stdio { args, .. } => ar_tools::gateway::browser::is(args),
        Transport::Remote { .. } => false,
    };
    servers.iter().filter(is).min_by_key(|server| server.created)
}

/// The names of the MCP servers `adapter`'s agent loads itself in `folder`.
pub fn own_names(adapter: &dyn ar_agents::Adapter, folder: &Path) -> Vec<String> {
    let home = std::env::home_dir().unwrap_or_default();
    let own = adapter.own_mcp_servers(Some(folder), &home);
    own.into_iter().filter(|server| server.enabled).map(|server| server.name).collect()
}

/// Gives `options` the app's gateway with every server of `hub`'s list
/// that's on behind it, and allows its search: what a thread works with,
/// wherever it works and whoever it is (a chat, a ticket's worker, a bot),
/// whichever agent runs it. The agent sees the gateway's two tools, however
/// many servers there are (`ar_tools::gateway`). A server the user signed in
/// to has its token, which the gateway has the app replace when it runs out.
/// Their arguments may say whom they're for: `owner`. With `own`, the agent
/// also loads the servers the user gave it, and those of these names aren't
/// behind the gateway a second time; without, it has only the app's.
pub fn for_thread(options: &mut StartOptions, hub: &Hub, owner: &Owner, own: Option<&[String]>) {
    launches_servers(options);
    options.without_own_mcp = own.is_none();
    let Some(program) = std::env::current_exe().ok() else {
        tracing::warn!("The app's own program isn't known: the session gets no MCP servers");
        return;
    };
    let mut behind = Vec::new();
    for (_, server) in launched(&servers(hub)) {
        if store::reserved(&server.name) {
            tracing::warn!(server = %server.name, "An MCP server has the name of one of the app's own: left out");
        } else if !own.is_some_and(|own| own.contains(&server.name)) {
            behind.push(server);
        }
    }
    if !behind.is_empty() {
        let socket = ar_tools::ipc::socket_path();
        options.mcp_servers.push(ar_agents::mcp::gateway(
            &program,
            &behind,
            &|name| owner.variable(name).or_else(|| std::env::var(name).ok()),
            Some(&socket),
        ));
        // Looking is free; a call is asked about as the tool it reaches.
        options.allowed_tools.push(format!("mcp__{}__{}", ar_agents::mcp::GATEWAY, ar_agents::mcp::GATEWAY_SEARCH));
    }
}

/// Those of `servers` sessions get (`store::applying`), each by its id and
/// with its values, and its token if the user signed in to it.
fn launched(servers: &[McpServer]) -> Vec<(String, ar_agents::mcp::Server)> {
    let state = state();
    store::applying(servers)
        .into_iter()
        .map(|server| {
            if state.kept == Kept::Unread && !server.transport.secret_names().is_empty() {
                tracing::warn!(server = %server.name, "The keyring hasn't answered: an MCP server starts without its values");
            }
            let mut launch = server.launch(&state.secrets);
            if let Some(signed) = state.tokens.of(&server.id) {
                with_token(&mut launch, &signed.grant.access);
            }
            (server.id.clone(), launch)
        })
        .collect()
}

/// Gives a server at a URL the bearer `access`, unless the user gave it an `Authorization` header of their own.
fn with_token(server: &mut ar_agents::mcp::Server, access: &str) {
    if let ar_agents::mcp::Transport::Remote { headers, .. } = &mut server.transport
        && !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
    {
        headers.push(("Authorization".to_owned(), ar_agents::mcp::Secret::new(format!("Bearer {access}"))));
    }
}

/// What the app has for a server asking for its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bearer {
    /// The `Authorization` value to send.
    Token(String),
    /// There's no sign-in, or it ran out for good: the user signs in.
    SignIn,
    /// The sign-in is there but couldn't be refreshed now (offline, say).
    Failed(String),
}

fn http() -> ar_http::Http {
    ar_http::Http::system()
}

/// The token to send to the server `id`, refreshed first if it ran out, was
/// refused (`rejected` is the value the server refused) or is about to.
/// Blocks on the network: call it off the UI thread.
pub fn bearer(id: &str, rejected: Option<&str>) -> Bearer {
    let lock = state().refreshing.entry(id.to_owned()).or_default().clone();
    // One refresh at a time per server: a second asker finds the first's result.
    let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(Signed { found, client, grant }) = state().tokens.of(id).cloned() else { return Bearer::SignIn };
    let refused = rejected.is_some_and(|rejected| rejected.strip_prefix("Bearer ").unwrap_or(rejected) == grant.access);
    if !refused && !grant.stale_at(ar_oauth::now()) {
        return Bearer::Token(grant.access);
    }
    match ar_oauth::refresh(&http(), &found, &client, &grant) {
        Ok(fresh) => {
            let access = fresh.access.clone();
            state().tokens.set(id, Signed { found, client, grant: fresh });
            tokens_changed();
            Bearer::Token(access)
        }
        Err(ar_oauth::Error::SignInAgain) => {
            tracing::info!(server = id, "An MCP server's sign-in ran out: the user signs in again");
            forget_tokens(id);
            Bearer::SignIn
        }
        Err(err) => Bearer::Failed(err.to_string()),
    }
}

/// The sign-in the user made to the server `id`, if any.
pub fn signed(id: &str) -> Option<Signed> {
    state().tokens.of(id).cloned()
}

/// Keeps a sign-in the user just made.
pub fn keep_signed(id: &str, signed: Signed) {
    state().tokens.set(id, signed);
    tokens_changed();
}

/// Forgets the sign-in to the server `id`.
pub fn forget_tokens(id: &str) {
    if state().tokens.remove(id) {
        tokens_changed();
    }
}

/// Has the main thread keep the tokens.
fn tokens_changed() {
    let sender = TOKENS_CHANGED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(sender) = sender {
        let _ = sender.try_send(());
    }
}

/// The server's id for the name the gateway knows it by.
pub fn id_of(hub: &Hub, name: &str) -> Option<String> {
    servers(hub).into_iter().find(|server| server.name == name).map(|server| server.id)
}

/// How the app's own client reaches `server`: as the gateway starts it
/// (`ar_agents::mcp::gateway_plan`), with the token refreshed if it ran out.
/// Blocks on the network (the probe's and the sign-in's thread).
pub struct Reach {
    pub transport: ar_agents::mcp::PlannedTransport,
    secrets: Vec<(String, ar_agents::mcp::Secret)>,
}

impl Reach {
    /// The value of the variable `name` the transport's environment and headers name.
    pub fn lookup(&self, name: &str) -> Option<String> {
        self.secrets.iter().find(|(variable, _)| variable == name).map(|(_, value)| value.expose().to_owned())
    }
}

/// `server` as the app's client reaches it, and what to tell the connecting client to refresh a refused token with.
pub fn reach(server: &McpServer) -> Option<(Reach, ar_tools::gateway::Ask)> {
    let mut launch = {
        let state = state();
        server.launch(&state.secrets)
    };
    let id = server.id.clone();
    // A token that ran out is refreshed before the server is asked at all.
    if let Bearer::Token(token) = bearer(&id, None) {
        with_token(&mut launch, token.strip_prefix("Bearer ").unwrap_or(&token));
    }
    let common = common();
    let plan =
        ar_agents::mcp::gateway_plan(&[launch], &|name| common.variable(name).or_else(|| std::env::var(name).ok()));
    let planned = plan.servers.into_iter().next()?;
    let ask: ar_tools::gateway::Ask = Arc::new(move |rejected: Option<&str>| match bearer(&id, rejected) {
        Bearer::Token(token) => Some(format!("Bearer {token}")),
        Bearer::SignIn | Bearer::Failed(_) => None,
    });
    Some((Reach { transport: planned.transport, secrets: plan.env }, ask))
}

/// How long a link of the app's own pool may sit unused before its server is stopped.
const POOL_IDLE: Duration = Duration::from_mins(10);

/// The app's own connections to the user's servers: for the threads of its own
/// agent, and for the scripts of its bots (`agent-hub call <server>.<tool>`).
static POOL: LazyLock<Arc<Pool>> = LazyLock::new(|| {
    keep_pool_tidy();
    Arc::new(Pool::new(env!("CARGO_PKG_VERSION"), common()))
});

/// Whom a server is started for when it's no thread's own.
fn common() -> Owner {
    Owner { name: "Agent Hub".to_owned(), scratch: settings::state_dir().join("mcp") }
}

/// The app's pool, with the servers that are on as they are now: one that
/// changed (itself, its values or its sign-in) is connected to again. Reads
/// the data and the keyring's copy only, never the network: call it where it's
/// cheap, and call the pool off the UI thread.
pub fn pool(hub: &Hub) -> Arc<Pool> {
    POOL.set(pooled(&servers(hub)));
    POOL.clone()
}

/// Lets go of the connections of a thread that's done with its servers.
pub fn close_thread(thread: &str) {
    POOL.close_thread(thread);
}

/// The tools of the user's servers as a thread of the app's own agent gets
/// them: those the probe last listed, without starting a server. The agent
/// finds each by searching, so a server adds only its name to what a turn
/// starts with.
#[derive(Debug, Default)]
pub struct UserTools {
    /// The servers that are on, by name.
    pub servers: Vec<String>,
    pub tools: Vec<AppTool>,
    /// The server and tool each of `tools` is, by its name.
    pub routes: HashMap<String, (String, String)>,
    /// Some server that's on was never listed: the probe is to be asked.
    pub unlisted: bool,
}

/// [`UserTools`], read from `hub`.
pub fn user_tools(hub: &Hub) -> UserTools {
    let servers = servers(hub);
    let listed = hub.read(store::tools).unwrap_or_else(|err| {
        tracing::error!("Could not read the MCP servers' tools: {err}");
        BTreeMap::default()
    });
    let states = hub.read(store::states).unwrap_or_default();
    let mut user = UserTools::default();
    for server in store::applying(&servers).into_iter().filter(|server| !store::reserved(&server.name)) {
        user.servers.push(server.name.clone());
        let Some(tools) = listed.get(&server.id) else {
            // One that failed, or needs a sign-in, is listed once it connects.
            user.unlisted |= states.get(&server.id).is_none_or(|state| state.health == Health::Connected);
            continue;
        };
        for tool in tools {
            let name = tool_name(&server.name, &tool.name, &user.routes);
            user.routes.insert(name.clone(), (server.name.clone(), tool.name.clone()));
            let mut input_schema = tool.schema.clone();
            if input_schema.get("type").is_none()
                && let Some(schema) = input_schema.as_object_mut()
            {
                schema.insert("type".into(), "object".into());
            }
            user.tools.push(AppTool { name, description: tool.description.clone(), input_schema, searched: true });
        }
    }
    user
}

/// The longest name of a tool every model takes.
const TOOL_NAME: usize = 64;

/// `mcp__<server>__<tool>` as every model takes it: its letters, digits, `-`
/// and `_`, short enough, and none of `taken`. A conversation keeps the names,
/// so the same server and tool always get the same one.
fn tool_name(server: &str, tool: &str, taken: &HashMap<String, (String, String)>) -> String {
    let full = format!("mcp__{server}__{tool}");
    let safe: String =
        full.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if safe == full && safe.len() <= TOOL_NAME && !taken.contains_key(&safe) {
        return safe;
    }
    // FNV-1a: the same in every version of the app.
    let hash = full
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    let tail = format!("_{:08x}", hash & 0xffff_ffff);
    let kept = safe.len().min(TOOL_NAME - tail.len());
    format!("{}{tail}", &safe[..kept])
}

/// The most of a text result the model is given.
const MOST_TEXT: usize = 100_000;

/// What `server` answered a call, as the app's own agent takes it: its
/// content, and whether the tool failed. The first answer over a connection
/// also says how the server is meant to be used, and that it's a new one when
/// the thread had one before.
pub fn answered(server: &str, answered: Answered) -> (Vec<ToolContent>, bool) {
    let Answered { result, connected } = answered;
    let is_error = result["isError"].as_bool().unwrap_or(false);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let cut = |mut said: String| {
        if said.len() > MOST_TEXT {
            said.truncate(said.floor_char_boundary(MOST_TEXT));
            said.push_str("\n[The rest is cut: the answer is too long.]");
        }
        ToolContent::Text(said)
    };
    let mut content: Vec<ToolContent> = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| match part["type"].as_str() {
            Some("text") => cut(text(&part["text"])),
            Some("image") => ToolContent::Image { media_type: text(&part["mimeType"]), data: text(&part["data"]) },
            Some("resource") => match part["resource"]["text"].as_str() {
                Some(said) => cut(said.to_owned()),
                None => ToolContent::Text(format!("[A file: {}]", text(&part["resource"]["uri"]))),
            },
            Some("resource_link") => ToolContent::Text(format!("{}: {}", text(&part["name"]), text(&part["uri"]))),
            other => ToolContent::Text(format!("[{}]", other.unwrap_or("something the app can't show"))),
        })
        .collect();
    if content.is_empty() {
        let structured = &result["structuredContent"];
        content.push(if structured.is_null() {
            ToolContent::Text("(no output)".into())
        } else {
            cut(structured.to_string())
        });
    }
    if let Some(connected) = connected {
        if connected.again {
            content.insert(
                0,
                ToolContent::Text(format!(
                    "[This is a new connection to the MCP server {server}: what it held from earlier calls is gone.]"
                )),
            );
        }
        if let Some(instructions) = connected.instructions {
            content.push(ToolContent::Text(format!("[How the server {server} is to be used: {instructions}]")));
        }
    }
    (content, is_error)
}

/// Those of `servers` sessions get, as the pool is to reach them.
fn pooled(servers: &[McpServer]) -> Vec<PoolServer> {
    use std::hash::{Hash as _, Hasher as _};

    let env = |name: &str| std::env::var(name).ok();
    store::applying(servers)
        .into_iter()
        .filter(|server| !store::reserved(&server.name))
        .filter_map(|server| {
            let (mut launch, token) = {
                let state = state();
                let token = state.tokens.of(&server.id).map(|signed| signed.grant.access.clone());
                (server.launch(&state.secrets), token)
            };
            // What it's started with, as one number. A token is left out: a
            // refreshed one is no reason to lose what a server holds.
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            let plan = ar_agents::mcp::gateway_plan(std::slice::from_ref(&launch), &env);
            serde_json::to_string(&plan.servers).unwrap_or_default().hash(&mut hasher);
            for (name, value) in &plan.env {
                (name, value.expose()).hash(&mut hasher);
            }
            (server.shared, token.is_some()).hash(&mut hasher);
            if let Some(token) = token {
                with_token(&mut launch, &token);
            }
            let plan = ar_agents::mcp::gateway_plan(&[launch], &env);
            let id = server.id.clone();
            let ask: ar_tools::gateway::Ask = Arc::new(move |rejected: Option<&str>| match bearer(&id, rejected) {
                Bearer::Token(token) => Some(format!("Bearer {token}")),
                Bearer::SignIn | Bearer::Failed(_) => None,
            });
            Some(PoolServer {
                planned: plan.servers.into_iter().next()?,
                values: plan.env.iter().map(|(name, value)| (name.clone(), value.expose().to_owned())).collect(),
                ask: Some(ask),
                shared: server.shared,
                fingerprint: hasher.finish(),
            })
        })
        .collect()
}

/// Starts the thread that stops the servers of the pool that sat unused.
fn keep_pool_tidy() {
    let spawned = std::thread::Builder::new().name("mcp-pool-idle".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_mins(1));
            POOL.close_idle(POOL_IDLE);
        }
    });
    if let Err(err) = spawned {
        tracing::warn!("Could not start the MCP pool's idle check: {err}");
    }
}

/// What a short session that only asks the agent what it offers starts with:
/// none of the user's servers (the app finds out how they're doing itself,
/// `crate::mcp_probe`), and none of the agent's own.
pub fn for_probe(options: &mut StartOptions) {
    options.without_own_mcp = true;
    launches_servers(options);
}

/// What the servers `options` names are started with.
fn launches_servers(options: &mut StartOptions) {
    options.mcp_launcher = std::env::current_exe().ok();
    options.runtime_dir = Some(runtime_dir());
}

/// The app's list, read from `hub`.
pub fn servers(hub: &Hub) -> Vec<McpServer> {
    hub.read(store::all).unwrap_or_else(|err| {
        tracing::error!("Could not read the MCP servers: {err}");
        Vec::new()
    })
}

/// Reads the values, and looks for new servers in the agents' own files
/// (which aren't brought in until the user imports them). Before any session starts.
pub fn init(cx: &mut App) {
    // What an earlier run's sessions left: nothing of this run is there yet.
    let _ = std::fs::remove_dir_all(runtime_dir().join("mcp"));
    let hub = data::hub(cx);
    init_tokens(&hub, cx);
    init_secrets(&hub, cx);
}

/// Reads the user's sign-ins, and sets up keeping them as they change.
fn init_tokens(hub: &Hub, cx: &mut App) {
    let (sender, receiver) = async_channel::unbounded::<()>();
    *TOKENS_CHANGED.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
    cx.spawn(async move |cx| {
        while receiver.recv().await.is_ok() {
            // Several changes at once are kept once.
            while receiver.try_recv().is_ok() {}
            cx.update(persist_tokens);
        }
    })
    .detach();
    let file = tokens_file();
    if std::env::var_os(KEEP_IN).is_some_and(|keep| keep == "file") {
        tokens_loaded(Tokens::read_file(&file).unwrap_or_default(), Kept::File);
        return;
    }
    // As for the values, the keyring is only asked once there's a server a sign-in could be to.
    if !servers(hub).iter().any(|server| matches!(server.transport, Transport::Remote { .. })) {
        tokens_loaded(Tokens::read_file(&file).unwrap_or_default(), Kept::Keyring);
        return;
    }
    let read = keyring::read(TOKENS_KEYRING, cx);
    match cx.foreground_executor().block_with_timeout(KEYRING_WAIT, read) {
        Ok(read) => take_tokens(read, &file),
        Err(read) => {
            tracing::warn!("The keyring is slow to answer: MCP servers need a sign-in until it does");
            cx.spawn(async move |cx| {
                let read = read.await;
                cx.update(|cx| {
                    let saved_meanwhile = !state().tokens.is_empty();
                    take_tokens(read, &tokens_file());
                    if saved_meanwhile {
                        persist_tokens(cx);
                    }
                    changed(cx);
                });
            })
            .detach();
        }
    }
}

fn take_tokens(read: anyhow::Result<Option<Vec<u8>>>, file: &Path) {
    match read {
        Ok(Some(bytes)) => match Tokens::from_bytes(&bytes) {
            Ok(tokens) => tokens_loaded(tokens, Kept::Keyring),
            Err(err) => {
                tracing::error!("Could not read the MCP sign-ins from the keyring: {err}");
                tokens_loaded(Tokens::default(), Kept::Keyring);
            }
        },
        Ok(None) => tokens_loaded(Tokens::read_file(file).unwrap_or_default(), Kept::Keyring),
        Err(err) => {
            tracing::warn!("No keyring to keep the MCP sign-ins in ({err:#}): they're kept in a file");
            tokens_loaded(Tokens::read_file(file).unwrap_or_default(), Kept::File);
        }
    }
}

/// The sign-ins as read; those made while the keyring was awaited stay over them.
fn tokens_loaded(mut tokens: Tokens, kept: Kept) {
    let mut state = state();
    tokens.merge(std::mem::take(&mut state.tokens));
    state.tokens = tokens;
    state.tokens_kept = kept;
}

/// The file the sign-ins are in without a keyring.
fn tokens_file() -> PathBuf {
    settings::data_dir().join("mcp-tokens.json")
}

/// Writes the sign-ins where they're kept: the keyring, or else the file.
fn persist_tokens(cx: &mut App) {
    let (tokens, kept) = {
        let state = state();
        (state.tokens.clone(), state.tokens_kept)
    };
    let file = tokens_file();
    let write_file = |tokens: &Tokens, file: &Path| {
        if let Err(err) = tokens.write_file(file) {
            tracing::error!("Could not save the MCP sign-ins in {}: {err}", file.display());
        }
    };
    match kept {
        Kept::Unread => {}
        Kept::File => write_file(&tokens, &file),
        Kept::Keyring => {
            let write = keyring::write(TOKENS_KEYRING, &tokens.to_bytes(), cx);
            cx.spawn(async move |cx| match write.await {
                Ok(()) => {
                    let _ = std::fs::remove_file(&file);
                }
                Err(err) => {
                    tracing::warn!("Could not write to the keyring ({err:#}): the MCP sign-ins are kept in a file");
                    write_file(&tokens, &file);
                    state().tokens_kept = Kept::File;
                    cx.update(changed);
                }
            })
            .detach();
        }
    }
}

/// Reads the values from the keyring or the file.
fn init_secrets(hub: &Hub, cx: &mut App) {
    let file = secrets_file();
    if std::env::var_os(KEEP_IN).is_some_and(|keep| keep == "file") {
        loaded(Secrets::read_file(&file).unwrap_or_default(), Kept::File);
        after_load(cx);
        return;
    }
    // The keyring is only asked (and unlocked, if it's locked) once a server has a value in it.
    if !servers(hub).iter().any(|server| !server.transport.secret_names().is_empty()) {
        loaded(Secrets::read_file(&file).unwrap_or_default(), Kept::Keyring);
        after_load(cx);
        return;
    }
    let read = keyring::read(KEYRING, cx);
    // Sessions resumed as the app starts need the values: wait a moment for
    // them, and no longer than that for a keyring that asks to be unlocked.
    match cx.foreground_executor().block_with_timeout(KEYRING_WAIT, read) {
        Ok(read) => {
            take(read, &file);
            after_load(cx);
        }
        Err(read) => {
            tracing::warn!("The keyring is slow to answer: MCP servers start without their values until it does");
            cx.spawn(async move |cx| {
                let read = read.await;
                cx.update(|cx| {
                    let saved_meanwhile = !state().secrets.is_empty();
                    take(read, &file);
                    if saved_meanwhile {
                        persist(cx);
                    }
                    after_load(cx);
                    changed(cx);
                });
            })
            .detach();
        }
    }
}

/// Takes what the keyring said: its values, or the file's without one.
fn take(read: anyhow::Result<Option<Vec<u8>>>, file: &Path) {
    match read {
        Ok(Some(bytes)) => match Secrets::from_bytes(&bytes) {
            Ok(secrets) => loaded(secrets, Kept::Keyring),
            Err(err) => {
                tracing::error!("Could not read the MCP servers' values from the keyring: {err}");
                loaded(Secrets::default(), Kept::Keyring);
            }
        },
        // Nothing there yet; what a run without a keyring left in the file moves over at the next change.
        Ok(None) => loaded(Secrets::read_file(file).unwrap_or_default(), Kept::Keyring),
        Err(err) => {
            tracing::warn!("No keyring to keep the MCP servers' values in ({err:#}): they're kept in a file");
            loaded(Secrets::read_file(file).unwrap_or_default(), Kept::File);
        }
    }
}

/// The values as read; what was saved while the keyring was awaited stays over them.
fn loaded(mut secrets: Secrets, kept: Kept) {
    let mut state = state();
    secrets.merge(std::mem::take(&mut state.secrets));
    state.secrets = secrets;
    state.kept = kept;
}

/// Once the values are read: a look for new servers in the agents' files, to offer.
fn after_load(cx: &mut App) {
    scan(data::settings().read(|settings| settings.repos.clone()), cx);
}

/// The servers in the agents' own files: the user's, and those of `repos`.
fn read_own(repos: &[PathBuf]) -> Vec<Own> {
    let Some(home) = std::env::home_dir() else { return Vec::new() };
    let mut own = Vec::new();
    for agent in AgentKind::ALL {
        let Some(adapter) = agents::adapter(agent) else { continue };
        let places = std::iter::once(None).chain(repos.iter().map(Some));
        for repo in places {
            for found in adapter.own_mcp_servers(repo.map(PathBuf::as_path), &home) {
                own.push(Own { agent, repo: repo.cloned(), found });
            }
        }
    }
    own
}

/// Copies the agents' files that can hold servers into today's backup
/// folder, under `mcp` with each file's whole path.
fn back_up(repos: &[PathBuf]) {
    let Some(home) = std::env::home_dir() else { return };
    let data_dir = settings::data_dir();
    let mut files = Vec::new();
    for agent in AgentKind::ALL {
        let Some(adapter) = agents::adapter(agent) else { continue };
        files.extend(adapter.mcp_config_files(None, &home));
        for repo in repos {
            files.extend(adapter.mcp_config_files(Some(repo), &home));
        }
    }
    files.sort();
    files.dedup();
    for file in files {
        let under: PathBuf = std::iter::once(Component::Normal("mcp".as_ref()))
            .chain(file.components().filter(|part| matches!(part, Component::Normal(_))))
            .collect();
        match ar_data::backup_file(&file, &under, &data_dir) {
            Ok(Some(copy)) => {
                tracing::info!("Copied {} to {} before importing its MCP servers", file.display(), copy.display());
            }
            Ok(None) => {}
            Err(err) => tracing::error!("Could not copy {} aside: {err}", file.display()),
        }
    }
}

/// A server of an agent's own files an import can bring in, and whether
/// the app's list has it already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub own: Own,
    pub listed: bool,
}

/// Looks, off the UI thread, for what an import from the agents' own files
/// (the user's, and those of `repos`) can bring in: each server once.
pub fn candidates(repos: Vec<PathBuf>, cx: &mut App) -> Task<Vec<Candidate>> {
    let hub = data::hub(cx);
    cx.background_spawn(async move {
        let existing = servers(&hub);
        let mut keys = std::collections::BTreeSet::new();
        read_own(&repos)
            .into_iter()
            .filter(|own| keys.insert(own.key()))
            .filter(|own| !store::reserved(&own.found.name))
            .map(|own| Candidate { listed: store::listed(&own, &existing), own })
            .collect()
    })
}

/// Brings `chosen` into the app's list, with their values, after copying the
/// agents' files (the user's and those of `repos`) aside. The others of
/// `shown` aren't offered again.
pub fn import_chosen(chosen: &[Own], shown: &[Own], repos: &[PathBuf], cx: &mut App) {
    if !chosen.is_empty() {
        back_up(repos);
    }
    let hub = data::hub(cx);
    import(chosen, shown.iter().map(Own::key).collect(), &hub, cx);
}

/// Brings `own` into the app's list, with their values, and notes them and
/// `dealt_with` (keys) as seen.
fn import(own: &[Own], dealt_with: Vec<String>, hub: &Hub, cx: &mut App) {
    let existing = match hub.read(store::all) {
        Ok(read) => read,
        Err(err) => {
            tracing::error!("Could not read the MCP servers: {err}");
            return;
        }
    };
    // What the user chose comes in, even one they had left or deleted before.
    let mut imports =
        store::plan_import(own, &existing, &state().secrets, &std::collections::BTreeSet::new(), clock::now());
    for key in dealt_with {
        if !imports.seen.contains(&key) {
            imports.seen.push(key);
        }
    }
    let count = imports.servers.len();
    if !imports.values.is_empty() {
        let mut state = state();
        for (id, values) in &imports.values {
            state.secrets.set(id, values.clone());
        }
    }
    let seen = imports.seen.clone();
    if let Err(err) = hub.apply(&Actor::App, &McpAction::Import { servers: imports.servers, seen: imports.seen }) {
        tracing::error!("Could not import the agents' MCP servers: {err}");
        return;
    }
    if count > 0 {
        tracing::info!(count, "Imported MCP servers from the agents' own configuration");
    }
    if !imports.values.is_empty() {
        persist(cx);
    }
    state().found.retain(|found| !seen.contains(&found.key()));
    changed(cx);
}

/// Looks, off the UI thread, for servers in the agents' own files (the
/// user's and those of `repos`) that the app hasn't dealt with.
pub fn scan(repos: Vec<PathBuf>, cx: &mut App) {
    let hub = data::hub(cx);
    cx.spawn(async move |cx| {
        let found = cx
            .background_spawn(async move {
                let seen = hub.read(store::seen).unwrap_or_default();
                let mut own = read_own(&repos);
                own.retain(|own| !seen.contains(&own.key()));
                let mut keys = std::collections::BTreeSet::new();
                own.retain(|own| keys.insert(own.key()));
                (repos, own)
            })
            .await;
        cx.update(|cx| {
            let (repos, own) = found;
            let fresh = {
                let mut state = state();
                // What was looked at is as found now; the rest stays.
                let looked = |found: &Own| found.repo.as_ref().is_none_or(|repo| repos.contains(repo));
                let before = state.found.clone();
                state.found.retain(|found| !looked(found));
                state.found.extend(own);
                state.found != before
            };
            if fresh {
                changed(cx);
            }
        });
    })
    .detach();
}

/// Saves `server` (a new one, or one changed), with `values` for its
/// environment variables or headers: a name without one keeps the value it had.
pub fn save(server: McpServer, values: BTreeMap<String, String>, cx: &mut App) {
    {
        let mut state = state();
        let mut kept = state.secrets.of(&server.id).cloned().unwrap_or_default();
        kept.extend(values);
        kept.retain(|name, _| server.transport.secret_names().contains(name));
        state.secrets.set(&server.id, kept);
    }
    persist(cx);
    data::apply(Actor::Operator, McpAction::Save { server }, cx);
    changed(cx);
}

/// Deletes the server `id` and its values.
pub fn delete(id: &str, cx: &mut App) {
    state().secrets.remove(id);
    persist(cx);
    forget_tokens(id);
    data::apply(Actor::Operator, McpAction::Delete { id: id.to_owned() }, cx);
    changed(cx);
}

/// Writes the values where they're kept: the keyring, or else the file.
fn persist(cx: &mut App) {
    let (secrets, kept) = {
        let state = state();
        (state.secrets.clone(), state.kept)
    };
    let file = secrets_file();
    match kept {
        // Not read yet: written once the keyring has answered and the values are merged.
        Kept::Unread => {}
        Kept::File => write_file(&secrets, &file),
        Kept::Keyring => {
            let write = keyring::write(KEYRING, &secrets.to_bytes(), cx);
            cx.spawn(async move |cx| match write.await {
                // What a run without a keyring left in the file is in the keyring now.
                Ok(()) => {
                    let _ = std::fs::remove_file(&file);
                }
                Err(err) => {
                    tracing::warn!(
                        "Could not write to the keyring ({err:#}): the MCP servers' values are kept in a file"
                    );
                    write_file(&secrets, &file);
                    state().kept = Kept::File;
                    cx.update(changed);
                }
            })
            .detach();
        }
    }
}

fn write_file(secrets: &Secrets, file: &Path) {
    if let Err(err) = secrets.write_file(file) {
        tracing::error!("Could not save the MCP servers' values in {}: {err}", file.display());
    }
}

#[cfg(test)]
mod tests {
    use ar_store::mcp::{McpTool, Probed, Transport};
    use ar_tools::gateway::Connected;

    use super::*;

    fn server(name: &str, enabled: bool) -> McpServer {
        McpServer {
            id: format!("{name}-id"),
            name: name.into(),
            transport: Transport::Stdio {
                command: format!("{name}-mcp"),
                args: Vec::new(),
                env: Vec::new(),
                cwd: None,
            },
            enabled,
            shared: false,
            created: 1,
            imported_from: None,
        }
    }

    #[test]
    fn the_browser_is_the_first_added_of_its_kind() {
        let chrome = |name: &str, created| {
            let (command, args) = ar_tools::gateway::browser::command();
            let transport = Transport::Stdio { command, args, env: Vec::new(), cwd: None };
            McpServer { transport, created, ..server(name, true) }
        };
        assert_eq!(browser(&[server("notes", true)]), None);
        let servers = [chrome("another", 9), server("notes", true), chrome("browser", 3)];
        assert_eq!(browser(&servers), Some(&servers[2]));
    }

    fn connected(hub: &Hub, server: &McpServer, tools: &[&str]) {
        hub.apply(&Actor::Operator, &McpAction::Save { server: server.clone() }).unwrap();
        let listed = tools.iter().map(|name| McpTool {
            name: (*name).into(),
            description: "Does it.".into(),
            schema: serde_json::json!({"properties": {}}),
        });
        let probed = Probed { health: Health::Connected, tools: 1, listed: listed.collect(), error: None };
        let probe = Actor::Connector { name: store::PROBE_CONNECTOR.into() };
        hub.apply(&probe, &McpAction::Probed { server: server.id.clone(), asked: 1, probed }).unwrap();
    }

    #[test]
    fn the_apps_own_agent_is_given_the_listed_tools_of_the_servers_that_are_on_to_search_for() {
        let hub = Hub::in_memory().unwrap();
        connected(&hub, &server("notes", true), &["add", "a.tool/with odd signs", &"long".repeat(30)]);
        connected(&hub, &server("off", false), &["add"]);
        let user = user_tools(&hub);
        assert_eq!((user.servers.as_slice(), user.unlisted), (["notes".to_owned()].as_slice(), false));
        let names: Vec<&str> = user.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names[0], "mcp__notes__add");
        assert!(user.tools.iter().all(|tool| tool.searched && tool.input_schema["type"] == "object"));
        // Every name is one a model takes, and leads to the server's own.
        for name in &names {
            assert!(name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "{name}");
        }
        assert!(names[1].starts_with("mcp__notes__a_tool_with_odd_signs_"), "{names:?}");
        assert_eq!(user.routes[names[1]], ("notes".to_owned(), "a.tool/with odd signs".to_owned()));
        assert_eq!(user_tools(&hub).routes, user.routes, "the same names every time");
        // A server never listed is for the probe to look at; one that's off isn't.
        hub.apply(&Actor::Operator, &McpAction::Save { server: server("new", true) }).unwrap();
        let user = user_tools(&hub);
        assert_eq!((user.servers.len(), user.unlisted, user.tools.len()), (2, true, 3));
    }

    #[test]
    fn a_servers_answer_is_its_content_with_how_to_use_it_once_a_connection() {
        let result = serde_json::json!({"content": [
            {"type": "text", "text": "A red pixel."},
            {"type": "image", "mimeType": "image/png", "data": "AQID"},
            {"type": "resource_link", "name": "log", "uri": "file:///log"},
        ]});
        let (content, is_error) = answered("notes", Answered { result, connected: None });
        assert!(!is_error);
        assert_eq!(
            content,
            [
                ToolContent::Text("A red pixel.".into()),
                ToolContent::Image { media_type: "image/png".into(), data: "AQID".into() },
                ToolContent::Text("log: file:///log".into()),
            ]
        );
        let result = serde_json::json!({"content": [], "structuredContent": {"n": 1}, "isError": true});
        let connected = Connected { instructions: Some("Ask first.".into()), again: true };
        let (content, is_error) = answered("notes", Answered { result, connected: Some(connected) });
        assert!(is_error);
        let texts: Vec<&str> = content
            .iter()
            .map(|part| match part {
                ToolContent::Text(text) => text.as_str(),
                ToolContent::Image { .. } => "",
            })
            .collect();
        assert!(texts[0].contains("new connection") && texts[1] == r#"{"n":1}"# && texts[2].contains("Ask first."));
        let long = serde_json::json!({"content": [{"type": "text", "text": "é".repeat(MOST_TEXT)}]});
        let (content, _) = answered("notes", Answered { result: long, connected: None });
        let ToolContent::Text(text) = &content[0] else { panic!("text") };
        assert!(text.len() < MOST_TEXT + 100 && text.ends_with("too long.]"));
    }

    #[test]
    fn only_a_change_to_how_a_server_is_reached_shared_or_signed_in_to_changes_its_fingerprint() {
        let one = server("one", true);
        let fingerprint = |servers: &[McpServer]| pooled(servers)[0].fingerprint;
        let before = fingerprint(std::slice::from_ref(&one));
        // Another server beside it is nothing to it.
        assert_eq!(pooled(&[server("another", true), one.clone()])[1].fingerprint, before);
        assert_ne!(fingerprint(&[McpServer { shared: true, ..one.clone() }]), before);
        let moved = Transport::Stdio { command: "other".into(), args: Vec::new(), env: Vec::new(), cwd: None };
        assert_ne!(fingerprint(&[McpServer { transport: moved, ..one }]), before);
    }

    /// The names of the servers behind the gateway `options` were given.
    fn behind(options: &StartOptions) -> Vec<String> {
        let gateway = options.mcp_servers.iter().find(|server| server.name == ar_agents::mcp::GATEWAY).unwrap();
        let ar_agents::mcp::Transport::Stdio { args, .. } = &gateway.transport else { panic!("a stdio gateway") };
        ar_agents::mcp::gateway_servers(&args[1]).unwrap().into_iter().map(|planned| planned.name).collect()
    }

    /// Each kind of session gets every server that's on behind the gateway, wherever it works.
    #[test]
    fn every_session_gets_every_server_thats_on() {
        let hub = Hub::in_memory().unwrap();
        for server in [server("thunderbird", true), server("sentry", true), server("linear-server", true)] {
            hub.apply(&Actor::Operator, &McpAction::Save { server }).unwrap();
        }
        hub.apply(&Actor::Operator, &McpAction::Save { server: server("off", false) }).unwrap();
        let every = ["linear-server", "sentry", "thunderbird"];
        // What a thread starts with doesn't depend on where it works, whose it is or which agent runs it.
        let mut options = StartOptions::default();
        let owner = Owner { name: "AH-1".into(), scratch: "/scratch".into() };
        for_thread(&mut options, &hub, &owner, None);
        assert_eq!(behind(&options), every);
        assert!(options.without_own_mcp);
        // An agent run as the user has it keeps its own servers, and none is there twice.
        let mut as_it_is = StartOptions::default();
        for_thread(&mut as_it_is, &hub, &owner, Some(&["sentry".to_owned(), "notes".to_owned()]));
        assert_eq!(behind(&as_it_is), ["linear-server", "thunderbird"]);
        assert!(!as_it_is.without_own_mcp);
        let ar_agents::mcp::Transport::Stdio { env, .. } = &options.mcp_servers[0].transport else { panic!() };
        assert!(
            env.iter().any(|(name, _)| name == ar_agents::mcp::GATEWAY_APP_SOCKET),
            "the gateway can reach the app"
        );
    }

    #[test]
    fn a_signed_in_server_gets_its_token_unless_the_user_gave_it_a_header() {
        let remote = |headers: Vec<(String, ar_agents::mcp::Secret)>| ar_agents::mcp::Server {
            name: "linear".into(),
            transport: ar_agents::mcp::Transport::Remote {
                kind: ar_agents::mcp::RemoteKind::Http,
                url: "https://mcp.test".into(),
                headers,
            },
            trusted: false,
        };
        let mut plain = remote(Vec::new());
        with_token(&mut plain, "tok");
        let ar_agents::mcp::Transport::Remote { headers, .. } = &plain.transport else { panic!() };
        assert_eq!((headers[0].0.as_str(), headers[0].1.expose()), ("Authorization", "Bearer tok"));
        let own = vec![("authorization".to_owned(), ar_agents::mcp::Secret::new("Basic x"))];
        let mut given = remote(own);
        with_token(&mut given, "tok");
        let ar_agents::mcp::Transport::Remote { headers, .. } = &given.transport else { panic!() };
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].1.expose(), "Basic x");
    }
}
