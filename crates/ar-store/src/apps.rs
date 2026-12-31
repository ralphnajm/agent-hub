//! Running a repo's app: the commands that start it, and the ports each folder has.
//!
//! What starts a repo's app is kept here, on this computer ([`RepoApp`]), and never in the repo, so
//! that nothing pulled or reviewed changes what runs. The commands found in the repo's files
//! ([`ar_repo::start`]) are only offered.
//!
//! An app that runs is a [`Process`] with [`AppRun`] set: it belongs to its folder (a repo's
//! checkout or a worktree), whichever chat there started it, and takes the place of the one before
//! ([`AppAction::Run`]). A pull request whose work is checked out nowhere runs in a folder made for it
//! ([`copy_folder`]). Each folder has [`PORTS`] ports of its own ([`AppFolder`]), so the apps of
//! several run side by side; the connector picks them as it first starts one there.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};

use crate::processes::{self, AppRun, CONNECTOR, CopyOf, Process, StartSpec};

/// How many ports each folder has.
pub const PORTS: u16 = 10;
/// The first and last ports given to folders: under those the systems hand out by themselves.
const FIRST: u16 = 21_000;
const LAST: u16 = 30_999;

/// A command that starts a repo's app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCommand {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A shell command.
    pub command: String,
    /// The folder within the checkout to run it in, when not the checkout itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

impl AppCommand {
    /// What was typed for one, trimmed.
    ///
    /// # Errors
    /// Why it can't be one: there's no command, or its folder isn't within the checkout.
    pub fn new(name: &str, command: &str, folder: &str) -> Result<Self, String> {
        let given = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        let made = Self {
            name: given(name),
            command: given(command).ok_or("Write a command")?,
            folder: given(folder).map(PathBuf::from).filter(|folder| folder != Path::new(".")),
        };
        made.check().map(|()| made)
    }

    fn check(&self) -> Result<(), String> {
        let inside =
            |folder: &Path| folder.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        match &self.folder {
            _ if self.command.trim().is_empty() => Err("Write a command".into()),
            Some(folder) if !inside(folder) => Err(format!("{} isn't a folder within the repo", folder.display())),
            _ => Ok(()),
        }
    }

    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.command)
    }

    /// Whether they run the same, whatever they're called.
    pub fn runs_as(&self, other: &Self) -> bool {
        self.command == other.command && self.folder == other.folder
    }
}

/// How a repo's app is run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoApp {
    pub repo: PathBuf,
    /// The user's own commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<AppCommand>,
    /// The one last picked, found or their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<AppCommand>,
    /// Runs before the first start in a folder, such as `npm install`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    /// Starting it in one folder stops it in the others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_at_a_time: bool,
}

impl Entity for RepoApp {
    const KIND: &'static str = "repo_app";
    fn id(&self) -> String {
        self.repo.display().to_string()
    }
}

impl RepoApp {
    /// The commands to pick from: the user's own, then those of `found` they don't have.
    pub fn choices(&self, found: &[AppCommand]) -> Vec<AppCommand> {
        let new = found.iter().filter(|one| !self.commands.iter().any(|own| own.runs_as(one)));
        self.commands.iter().chain(new).cloned().collect()
    }

    /// The one to run: that last picked while it's among `choices`, else the first.
    pub fn choice(&self, choices: &[AppCommand]) -> Option<AppCommand> {
        let picked = self.picked.as_ref().and_then(|picked| choices.iter().find(|one| one.runs_as(picked)));
        picked.or(choices.first()).cloned()
    }
}

/// A folder an app was started in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppFolder {
    pub folder: PathBuf,
    /// When the folder was made, as its file system says: another made at the same path is a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<i64>,
    /// The first of its [`PORTS`] ports.
    pub port: u16,
    /// The command to run first that went well here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<String>,
}

impl Entity for AppFolder {
    const KIND: &'static str = "app_folder";
    fn id(&self) -> String {
        self.folder.display().to_string()
    }
}

/// How `repo`'s app is run.
pub fn of_repo(read: &Reader<'_>, repo: &Path) -> Result<RepoApp, Error> {
    let kept = read.get::<RepoApp>(&repo.display().to_string())?;
    Ok(kept.unwrap_or_else(|| RepoApp { repo: repo.to_path_buf(), ..RepoApp::default() }))
}

/// The folder that pull request `review` (its id, such as `r12`) of `repo` runs in when its work is
/// checked out nowhere: among the app's own data, away from the user's folders.
pub fn copy_folder(repo: &Path, review: &str) -> PathBuf {
    let name = repo.file_name().map_or_else(|| "repo".into(), |name| name.to_string_lossy());
    crate::settings::data_dir().join("apps").join(format!("{name}-{review}"))
}

/// The folders apps were started in.
pub fn folders(read: &Reader<'_>) -> Result<Vec<AppFolder>, Error> {
    read.all::<AppFolder>()
}

/// `folder`'s app: the one that runs, else the last that did.
pub fn in_folder(read: &Reader<'_>, folder: &Path) -> Result<Option<Process>, Error> {
    let folder = folder.display().to_string();
    let found = read.filter::<Process>("json_extract(body, '$.app.folder') = ?2", &[&folder])?;
    Ok(found.into_iter().max_by_key(|process| (process.status.is_live(), process.number())))
}

/// The first port of the block for a folder to have: from block `from` on, the first that no other
/// folder of `kept` has and that's `free` on this computer; `None` when none is.
pub fn pick_ports(kept: &[AppFolder], from: u16, free: impl Fn(u16) -> bool) -> Option<u16> {
    let blocks = (LAST - FIRST + 1) / PORTS;
    let from = from % blocks;
    (from..blocks)
        .chain(0..from)
        .map(|block| FIRST + block * PORTS)
        .find(|port| !kept.iter().any(|folder| folder.port == *port) && (*port..port + PORTS).all(&free))
}

/// Marks that the first command of `app` went well in its folder.
pub(crate) fn set_up(tx: &mut Tx<'_>, app: &AppRun) -> Result<(), Refused> {
    if let Some(mut folder) = tx.read().get::<AppFolder>(&app.folder.display().to_string()).map_err(stored)? {
        folder.ready.clone_from(&app.first);
        tx.put(&folder);
    }
    Ok(())
}

/// The changes to how apps run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    /// Runs `command` as `folder`'s app, for chat `thread` of `repo`, in place of the one that runs.
    /// It's the one picked from then on.
    Run {
        thread: String,
        repo: PathBuf,
        folder: PathBuf,
        /// What to check out in `folder`, when it's one made for that.
        copy: Option<CopyOf>,
        command: AppCommand,
    },
    /// Picks `command` for the next start.
    Pick {
        repo: PathBuf,
        command: AppCommand,
    },
    /// Adds `command` to the user's own, in place of one that runs the same.
    Add {
        repo: PathBuf,
        command: AppCommand,
    },
    Remove {
        repo: PathBuf,
        command: AppCommand,
    },
    /// What runs before the first start in a folder; nothing when empty.
    SetFirst {
        repo: PathBuf,
        first: String,
    },
    SetOneAtATime {
        repo: PathBuf,
        on: bool,
    },
    /// The connector is about to start an app in `folder`: what's kept of it, and the folders that
    /// are gone, whose ports are free again.
    Take {
        folder: AppFolder,
        gone: Vec<PathBuf>,
    },
}

impl Action for AppAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Run { .. } => "app.run",
            Self::Pick { .. } => "app.pick",
            Self::Add { .. } => "app.add_command",
            Self::Remove { .. } => "app.remove_command",
            Self::SetFirst { .. } => "app.set_first",
            Self::SetOneAtATime { .. } => "app.set_one_at_a_time",
            Self::Take { .. } => "app.take_folder",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        // What runs on the user's computer without asking is theirs to say: no agent's or bot's.
        let allowed = match self {
            Self::Take { .. } => matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR),
            _ => matches!(tx.actor(), Actor::Operator),
        };
        if !allowed {
            return Err(Refused::NotAllowed("Only the user runs apps and changes how they run".into()));
        }
        match self {
            Self::Run { thread, repo, folder, copy, command } => {
                command.check().map_err(Refused::Invalid)?;
                let first = change(tx, repo, |app| app.picked = Some(command.clone()))?.first;
                let spec = StartSpec {
                    thread: thread.clone(),
                    command: command.command.clone(),
                    folder: command.folder.as_ref().map_or_else(|| folder.clone(), |within| folder.join(within)),
                    name: command.name.clone(),
                    env: Vec::new(),
                    by: processes::who(tx.actor()),
                    script: None,
                    wake: None,
                    app: Some(AppRun {
                        folder: folder.clone(),
                        repo: repo.clone(),
                        copy: copy.clone(),
                        first,
                        after: Vec::new(),
                    }),
                };
                processes::start_in(tx, spec)?;
            }
            Self::Pick { repo, command } => {
                change(tx, repo, |app| app.picked = Some(command.clone()))?;
            }
            Self::Add { repo, command } => {
                command.check().map_err(Refused::Invalid)?;
                change(tx, repo, |app| match app.commands.iter_mut().find(|own| own.runs_as(command)) {
                    Some(own) => own.clone_from(command),
                    None => app.commands.push(command.clone()),
                })?;
            }
            Self::Remove { repo, command } => {
                change(tx, repo, |app| app.commands.retain(|own| own != command))?;
            }
            Self::SetFirst { repo, first } => {
                let first = Some(first.trim().to_owned()).filter(|first| !first.is_empty());
                change(tx, repo, |app| app.first = first)?;
            }
            Self::SetOneAtATime { repo, on } => {
                change(tx, repo, |app| app.one_at_a_time = *on)?;
            }
            Self::Take { folder, gone } => {
                let has = |other: &AppFolder| other.port == folder.port && other.folder != folder.folder;
                for id in gone {
                    tx.delete::<AppFolder>(&id.display().to_string());
                }
                if folders(&tx.read()).map_err(stored)?.iter().any(has) {
                    return Err(Refused::Invalid(format!("Another folder has port {}", folder.port)));
                }
                tx.put(folder);
            }
        }
        Ok(())
    }
}

/// Changes how `repo`'s app is run: what it is then.
fn change(tx: &mut Tx<'_>, repo: &Path, change: impl FnOnce(&mut RepoApp)) -> Result<RepoApp, Refused> {
    let before = of_repo(&tx.read(), repo).map_err(stored)?;
    let mut app = before.clone();
    change(&mut app);
    if app != before {
        tx.put(&app);
    }
    Ok(app)
}

#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn stored(err: Error) -> Refused {
    Refused::Invalid(err.to_string())
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;
    use crate::processes::{ProcessAction, START, STOP, Status};
    use crate::testing::whole;

    fn connector() -> Actor {
        Actor::Connector { name: CONNECTOR.into() }
    }

    fn command(command: &str) -> AppCommand {
        AppCommand::new("", command, "").unwrap()
    }

    fn run(hub: &Hub, folder: &str, line: &str) -> String {
        let (repo, folder) = (whole("/work/shop").into(), PathBuf::from(whole(folder)));
        let run =
            AppAction::Run { thread: "t".into(), repo, folder: folder.clone(), copy: None, command: command(line) };
        hub.apply(&Actor::Operator, &run).unwrap();
        hub.read(|read| in_folder(read, &folder)).unwrap().unwrap().id
    }

    fn did(hub: &Hub, action: &ProcessAction) {
        hub.apply(&connector(), action).unwrap();
    }

    fn started(hub: &Hub, id: &str, run: u32) {
        did(hub, &ProcessAction::Started { id: id.into(), run, pid: 42 });
    }

    fn ended(hub: &Hub, id: &str, run: u32) {
        did(
            hub,
            &ProcessAction::Exited { id: id.into(), run, code: None, signal: Some("Killed".into()), tail: vec![] },
        );
    }

    fn status(hub: &Hub, id: &str) -> Status {
        hub.read(|read| processes::get(read, id)).unwrap().unwrap().status
    }

    /// What the connector was asked, in order.
    fn asked(hub: &Hub) -> Vec<String> {
        let effects = hub.pending_effects(CONNECTOR).unwrap();
        let word = |kind: &str| {
            if kind == START {
                "start"
            } else if kind == STOP {
                "stop"
            } else {
                "?"
            }
        };
        effects.iter().map(|e| format!("{} {}", word(&e.kind), e.payload["id"].as_str().unwrap())).collect()
    }

    #[test]
    fn a_folders_app_starts_once_the_one_before_it_has_ended() {
        let hub = Hub::in_memory().unwrap();
        let first = run(&hub, "/work/shop", "npm run dev");
        started(&hub, &first, 1);
        // A restart while it runs, then another command before that has started.
        let second = run(&hub, "/work/shop", "npm run dev");
        assert_eq!((status(&hub, &first), status(&hub, &second)), (Status::Stopping, Status::Starting));
        let third = run(&hub, "/work/shop", "npm start");
        assert_eq!(status(&hub, &second), Status::Exited, "it never started");
        assert_eq!(asked(&hub), ["start p1", "stop p1"]);
        ended(&hub, &first, 1);
        assert_eq!(asked(&hub), ["start p1", "stop p1", "start p3"]);
        started(&hub, &third, 1);
        assert_eq!(hub.read(|read| in_folder(read, Path::new(&whole("/work/shop")))).unwrap().unwrap().id, third);
        // One stopped while it waits doesn't start.
        let fourth = run(&hub, "/work/shop", "npm start");
        hub.apply(&Actor::Operator, &ProcessAction::Stop { id: fourth.clone() }).unwrap();
        ended(&hub, &third, 1);
        assert_eq!((asked(&hub).len(), status(&hub, &fourth)), (4, Status::Exited));
    }

    #[test]
    fn folders_run_side_by_side_unless_the_repo_has_one_at_a_time() {
        let hub = Hub::in_memory().unwrap();
        let (here, there) = (run(&hub, "/work/shop", "a"), run(&hub, "/work/tree", "a"));
        started(&hub, &here, 1);
        started(&hub, &there, 1);
        assert_eq!((status(&hub, &here), status(&hub, &there)), (Status::Running, Status::Running));
        let alone = AppAction::SetOneAtATime { repo: whole("/work/shop").into(), on: true };
        hub.apply(&Actor::Operator, &alone).unwrap();
        let again = run(&hub, "/work/tree", "a");
        assert_eq!((status(&hub, &here), status(&hub, &there)), (Status::Stopping, Status::Stopping));
        ended(&hub, &there, 1);
        assert_ne!(asked(&hub).last().unwrap(), &format!("start {again}"), "the other still runs");
        ended(&hub, &here, 1);
        assert_eq!(asked(&hub).last().unwrap(), &format!("start {again}"));
    }

    #[test]
    fn the_first_command_runs_once_in_a_folder_and_then_the_app() {
        let hub = Hub::in_memory().unwrap();
        let first = AppAction::SetFirst { repo: whole("/work/shop").into(), first: " npm install ".into() };
        hub.apply(&Actor::Operator, &first).unwrap();
        let folder = AppFolder { folder: whole("/work/shop").into(), made: None, port: 21_000, ready: None };
        hub.apply(&connector(), &AppAction::Take { folder: folder.clone(), gone: vec![] }).unwrap();
        let id = run(&hub, "/work/shop", "npm run dev");
        started(&hub, &id, 1);
        did(&hub, &ProcessAction::SetUp { id: id.clone(), run: 1 });
        let process = hub.read(|read| processes::get(read, &id)).unwrap().unwrap();
        assert_eq!((process.status, process.run), (Status::Starting, 2));
        assert_eq!(asked(&hub), ["start p1", "start p1"]);
        let kept = hub.read(folders).unwrap();
        assert_eq!(kept, [AppFolder { ready: Some("npm install".into()), ..folder }]);
        // Stopped as the first command ends, the app doesn't start.
        started(&hub, &id, 2);
        hub.apply(&Actor::Operator, &ProcessAction::Stop { id: id.clone() }).unwrap();
        did(&hub, &ProcessAction::SetUp { id: id.clone(), run: 2 });
        assert_eq!((status(&hub, &id), asked(&hub).len()), (Status::Exited, 3));
    }

    #[test]
    fn each_folder_has_ten_ports_no_other_has() {
        let hub = Hub::in_memory().unwrap();
        let take = |folder: &str, port, gone: Vec<PathBuf>| {
            let folder = AppFolder { folder: folder.into(), made: None, port, ready: None };
            hub.apply(&connector(), &AppAction::Take { folder, gone })
        };
        let kept = || hub.read(folders).unwrap();
        assert_eq!(pick_ports(&kept(), 0, |_| true), Some(21_000));
        take("/a", 21_000, vec![]).unwrap();
        assert_eq!(pick_ports(&kept(), 0, |_| true), Some(21_010));
        // One of the ten is another program's.
        assert_eq!(pick_ports(&kept(), 0, |port| port != 21_019), Some(21_020));
        // From any block on, and around.
        assert_eq!(pick_ports(&kept(), 999, |_| true), Some(30_990));
        assert_eq!(pick_ports(&kept(), 999, |port| port < 30_999), Some(21_010));
        assert_eq!(pick_ports(&kept(), 5, |_| false), None);
        assert!(take("/b", 21_000, vec![]).is_err());
        // The ports of a folder that's gone are free again.
        take("/b", 21_000, vec!["/a".into()]).unwrap();
        assert_eq!(kept().len(), 1);
    }

    #[test]
    fn the_users_own_commands_come_first_and_the_one_picked_stays() {
        let hub = Hub::in_memory().unwrap();
        let repo = PathBuf::from("/work/shop");
        let apply = |action| hub.apply(&Actor::Operator, &action).map(|_| ());
        let kept = || hub.read(|read| of_repo(read, &repo)).unwrap();
        let found = [command("npm run dev"), command("make dev")];
        assert_eq!(kept().choice(&kept().choices(&found)), Some(command("npm run dev")));
        assert_eq!(kept().choice(&kept().choices(&[])), None);
        let web = AppCommand::new("Web", "make dev", "web").unwrap();
        apply(AppAction::Add { repo: repo.clone(), command: web.clone() }).unwrap();
        assert_eq!(kept().choices(&found), [web.clone(), found[0].clone(), found[1].clone()]);
        apply(AppAction::Pick { repo: repo.clone(), command: found[1].clone() }).unwrap();
        assert_eq!(kept().choice(&kept().choices(&found)), Some(found[1].clone()));
        // Gone from the repo's files, it isn't run any more.
        assert_eq!(kept().choice(&kept().choices(&found[..1])), Some(web.clone()));
        // Another name for the same takes its place.
        let named = AppCommand { name: Some("Shop".into()), ..web.clone() };
        apply(AppAction::Add { repo: repo.clone(), command: named.clone() }).unwrap();
        assert_eq!(kept().commands, std::slice::from_ref(&named));
        apply(AppAction::Remove { repo: repo.clone(), command: named }).unwrap();
        assert_eq!(kept().commands, []);
        // None but the user says what runs.
        let agent = Actor::Agent { thread: "t".into() };
        assert!(hub.apply(&agent, &AppAction::Add { repo, command: web }).is_err());
    }

    #[test]
    fn a_command_runs_within_its_checkout() {
        assert!(AppCommand::new("", "  ", "").is_err());
        assert!(AppCommand::new("", "make", "../other").is_err());
        assert!(AppCommand::new("", "make", "/etc").is_err());
        assert_eq!(AppCommand::new("", "make", ".").unwrap().folder, None);
        let hub = Hub::in_memory().unwrap();
        let command = AppCommand::new("Web", "npm run dev", "apps/web").unwrap();
        let folder = PathBuf::from(whole("/work/shop"));
        let run =
            AppAction::Run { thread: "t".into(), repo: folder.clone(), folder: folder.clone(), copy: None, command };
        hub.apply(&Actor::Operator, &run).unwrap();
        let process = hub.read(|read| in_folder(read, &folder)).unwrap().unwrap();
        assert_eq!(
            (process.folder.as_path(), process.label().as_str()),
            (Path::new(&whole("/work/shop/apps/web")), "Web")
        );
        assert_eq!(process.app.unwrap().folder, folder);
    }
}
