//! The user's own Chrome as an MCP server: Playwright's
//! (<https://github.com/microsoft/playwright-mcp>), which reaches the tabs of
//! a running Chrome through Playwright's extension. The settings set it up as an
//! integration of its own; to the sessions it's a server like any other.
//!
//! Each thread's connection has tabs of its own there, in a tab group named
//! after the thread, and finds them again after a break.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// What the server is called unless the user names it otherwise.
pub const NAME: &str = "browser";
/// The variable with the extension's token, which connects without asking the user in Chrome.
pub const TOKEN: &str = "PLAYWRIGHT_MCP_EXTENSION_TOKEN";
/// Where the user gets the extension.
pub const EXTENSION_URL: &str =
    "https://chromewebstore.google.com/detail/playwright-extension/mmlmfjhmonkocbjadbfplnigmagldckm";
/// The extension's own page, which shows its token.
pub const TOKEN_URL: &str = "chrome-extension://mmlmfjhmonkocbjadbfplnigmagldckm/manage.html";
/// The extension's id: the name of its folder in a profile.
const EXTENSION: &str = "mmlmfjhmonkocbjadbfplnigmagldckm";
/// Set (in debug builds) to the program started instead of the user's Chrome, for the UI checks.
const TEST_CHROME: &str = "AR_TEST_CHROME";

const PACKAGE: &str = "@playwright/mcp";
/// The version tried with the extension (0.7.0) and with [`INIT`]: try both again before changing it.
const VERSION: &str = "0.0.88";

/// The option with the folder of the Chrome profile the extension is in.
const PROFILE: &str = "--profile-dir-name";
/// The profile's folder when the option is left out.
pub const DEFAULT_PROFILE: &str = "Default";

/// What the server runs in each tab ([`super::Owner`] writes it down for it).
pub(super) const INIT: &str = include_str!("browser_init.cjs");

/// What the agents are told, as the server says nothing itself.
pub(super) const INSTRUCTIONS: &str = "\
This is the user's own Chrome, signed in as them: do only what the task needs there. You have tabs of your own, in \
a group named after this thread, one of them open to start in (browser_navigate); they're still there after a \
break. Close those you're done with (browser_tabs). \
Do several actions in one call with browser_run_code_unsafe, whose code is `async (page) => { … }`: \
page.mouse.click(x, y), page.mouse.wheel(0, 600), page.keyboard.type('…'), page.keyboard.press('Enter'), \
page.waitForTimeout(500), page.goto(url), page.evaluate(() => …), \
page.locator('input[type=file]').setInputFiles('/full/path.pdf'); what it returns is the answer. \
See the page with browser_take_screenshot, type \"jpeg\" and scale \"css\": its pixels are then the coordinates to \
click at. In a window wider than about 1400 pixels call browser_resize first (1280 by 800, say), or the picture \
reaches you scaled down. Take one after a batch, not after each action, and read text with browser_find or \
page.evaluate instead. Give a filename, as a full path in your scratch folder, only for a screenshot to keep.";

/// The program that is the server, and its arguments.
pub fn command() -> (String, Vec<String>) {
    let package = format!("{PACKAGE}@{VERSION}");
    let args = [
        "-y",
        &package,
        "--extension",
        // Clicks at coordinates.
        "--caps=vision",
        // Uploads come from the scratch folder, which isn't the server's.
        "--allow-unrestricted-file-access",
        "--session-name=${AGENT_HUB_THREAD}",
        "--resume-session",
        // Otherwise it writes into the folder it starts in: the thread's repo.
        "--output-dir=${AGENT_HUB_SCRATCH}/browser",
        "--file-paths=absolute",
        "--init-page=${AGENT_HUB_BROWSER_INIT}",
        // It repeats each call as code otherwise.
        "--codegen=none",
    ];
    ("npx".to_owned(), args.map(str::to_owned).to_vec())
}

/// Whether a program started with `args` is Playwright's server in the user's Chrome.
pub fn is(args: &[String]) -> bool {
    let package = |arg: &String| arg.strip_prefix(PACKAGE).is_some_and(|rest| rest.is_empty() || rest.starts_with('@'));
    args.iter().any(package) && args.iter().any(|arg| arg == "--extension")
}

/// The folder of the Chrome profile a server started with `args` connects to.
pub fn profile(args: &[String]) -> &str {
    // The last one counts, as Playwright reads them.
    let given = args.iter().enumerate().rev().find_map(|(index, arg)| match arg.strip_prefix(PROFILE)? {
        "" => args.get(index + 1).map(String::as_str),
        rest => rest.strip_prefix('='),
    });
    given.filter(|folder| !folder.is_empty()).unwrap_or(DEFAULT_PROFILE)
}

/// `args` connecting to the Chrome profile in `folder`: the option set where it was, else last, and left out for
/// [`DEFAULT_PROFILE`].
pub fn with_profile(args: &[String], folder: &str) -> Vec<String> {
    let (mut kept, mut place) = (Vec::new(), None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.strip_prefix(PROFILE) {
            Some("") => {
                rest.next();
            }
            Some(value) if value.starts_with('=') => {}
            _ => {
                kept.push(arg.clone());
                continue;
            }
        }
        place.get_or_insert(kept.len());
    }
    if folder != DEFAULT_PROFILE {
        kept.insert(place.unwrap_or(kept.len()), format!("{PROFILE}={folder}"));
    }
    kept
}

/// A profile of the user's Chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// Its folder, as [`with_profile`] takes it.
    pub folder: String,
    /// What the user calls it; with its folder when another has the same name.
    pub name: String,
}

/// The profiles of the user's Chrome.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profiles {
    /// By name.
    pub all: Vec<Profile>,
    /// The folder of the one used last.
    pub last_used: Option<String>,
}

impl Profiles {
    /// What the user calls the profile in `folder`; the folder itself when it isn't known.
    pub fn name<'a>(&'a self, folder: &'a str) -> &'a str {
        self.all.iter().find(|profile| profile.folder == folder).map_or(folder, |profile| &profile.name)
    }

    /// The folder of the profile to set the browser up in: the one used last, unless only others have the
    /// extension already (`has`).
    pub fn suggested(&self, has: impl Fn(&str) -> bool) -> String {
        let last = self.last_used.as_deref();
        last.into_iter()
            .chain(self.all.iter().map(|profile| profile.folder.as_str()))
            .find(|folder| has(folder))
            .or(last)
            .or_else(|| self.all.first().map(|profile| profile.folder.as_str()))
            .unwrap_or(DEFAULT_PROFILE)
            .to_owned()
    }
}

/// Whether the extension is in the Chrome profile in `folder`; none when that can't be told.
pub fn has_extension(folder: &str) -> Option<bool> {
    extension_in(&user_data()?.join(folder))
}

/// [`has_extension`], by the extension's folder in `profile`, of which nothing is read.
fn extension_in(profile: &Path) -> Option<bool> {
    match std::fs::metadata(profile.join("Extensions").join(EXTENSION)) {
        Ok(found) => Some(found.is_dir()),
        // Without the profile itself, this isn't where Chrome keeps it.
        Err(err) if err.kind() == ErrorKind::NotFound && profile.is_dir() => Some(false),
        Err(_) => None,
    }
}

/// The user's Chrome, where Playwright looks for it.
pub fn chrome() -> Option<PathBuf> {
    if cfg!(debug_assertions)
        && let Some(program) = std::env::var_os(TEST_CHROME)
    {
        return Some(PathBuf::from(program)).filter(|program| program.is_file());
    }
    let places = if cfg!(target_os = "macos") {
        vec![PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")]
    } else if cfg!(windows) {
        ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|folder| PathBuf::from(folder).join("Google").join("Chrome").join("Application").join("chrome.exe"))
            .collect()
    } else {
        vec![PathBuf::from("/opt/google/chrome/chrome")]
    };
    places.into_iter().find(|program| program.is_file())
}

/// What Chrome is started with to open `url` in the profile in `folder`.
pub fn open_args(folder: &str, url: &str) -> [String; 2] {
    [format!("--profile-directory={folder}"), url.to_owned()]
}

/// The token in `pasted`: alone, or with its variable's name before it, as the extension copies it.
pub fn token(pasted: &str) -> &str {
    let pasted = pasted.trim();
    let value = pasted.strip_prefix(TOKEN).and_then(|rest| rest.trim_start().strip_prefix('=')).unwrap_or(pasted);
    value.trim().trim_matches(['"', '\''])
}

/// Reads the profiles from the user's Chrome; none when its file can't be read.
pub fn profiles() -> Profiles {
    let Some(file) = user_data().map(|folder| folder.join("Local State")) else { return Profiles::default() };
    match std::fs::read(&file) {
        Ok(text) => read_profiles(&text),
        Err(err) => {
            tracing::debug!("Couldn't read Chrome's profiles: {err}");
            Profiles::default()
        }
    }
}

/// Where Chrome keeps its profiles, as Playwright looks for it (`chromiumChannels.ts`).
fn user_data() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let home = std::env::home_dir();
    if cfg!(target_os = "macos") {
        Some(home?.join("Library/Application Support/Google/Chrome"))
    } else if cfg!(windows) {
        let local = set("LOCALAPPDATA").or_else(|| Some(home?.join("AppData").join("Local")))?;
        Some(local.join("Google").join("Chrome").join("User Data"))
    } else {
        set("CHROME_USER_DATA_DIR").or_else(|| {
            let config = set("CHROME_CONFIG_HOME").or_else(|| set("XDG_CONFIG_HOME"));
            Some(config.or_else(|| Some(home?.join(".config")))?.join("google-chrome"))
        })
    }
}

/// The profiles in Chrome's `Local State`, of which nothing else is read.
fn read_profiles(text: &[u8]) -> Profiles {
    #[derive(Deserialize)]
    struct LocalState {
        profile: Known,
    }
    #[derive(Deserialize)]
    struct Known {
        #[serde(default)]
        info_cache: BTreeMap<String, Info>,
        last_used: Option<String>,
    }
    #[derive(Deserialize)]
    struct Info {
        name: Option<String>,
    }
    let known = match serde_json::from_slice::<LocalState>(text) {
        Ok(state) => state.profile,
        Err(err) => {
            tracing::debug!("Couldn't read Chrome's profiles: {err}");
            return Profiles::default();
        }
    };
    let last_used = known.last_used.filter(|folder| known.info_cache.contains_key(folder));
    let mut all: Vec<Profile> = known
        .info_cache
        .into_iter()
        .map(|(folder, info)| Profile {
            name: info.name.filter(|name| !name.trim().is_empty()).unwrap_or_else(|| folder.clone()),
            folder,
        })
        .collect();
    let mut times = BTreeMap::<String, usize>::new();
    for profile in &all {
        *times.entry(profile.name.clone()).or_default() += 1;
    }
    for profile in &mut all {
        if times[&profile.name] > 1 {
            profile.name = format!("{} ({})", profile.name, profile.folder);
        }
    }
    all.sort_by_key(|profile| profile.name.to_lowercase());
    Profiles { all, last_used }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn chromes_profiles_are_read_by_name() {
        let state = br#"{
            "browser": {"enabled_labs_experiments": []},
            "profile": {
                "info_cache": {
                    "Default": {"name": "Personal", "user_name": "me@example.com"},
                    "Profile 1": {"name": "Client"},
                    "Profile 2": {"name": "Client"},
                    "Profile 4": {"name": "acme"},
                    "Profile 5": {"name": ""}
                },
                "last_used": "Profile 4"
            }
        }"#;
        let read = read_profiles(state);
        let all: Vec<_> = read.all.iter().map(|it| (it.folder.as_str(), it.name.as_str())).collect();
        assert_eq!(
            all,
            [
                ("Profile 4", "acme"),
                ("Profile 1", "Client (Profile 1)"),
                ("Profile 2", "Client (Profile 2)"),
                ("Default", "Personal"),
                ("Profile 5", "Profile 5"),
            ]
        );
        assert_eq!(read.last_used.as_deref(), Some("Profile 4"));
    }

    #[test]
    fn the_profile_with_the_extension_is_preferred_and_then_the_one_used_last() {
        let profile = |folder: &str, name: &str| Profile { folder: folder.into(), name: name.into() };
        let all = vec![profile("Profile 4", "Acme"), profile("Default", "Personal"), profile("Profile 1", "Side")];
        let profiles = Profiles { all, last_used: Some("Default".into()) };
        assert_eq!(profiles.suggested(|_| false), "Default");
        assert_eq!(profiles.suggested(|folder| folder == "Profile 1"), "Profile 1");
        assert_eq!(profiles.suggested(|folder| folder != "Profile 1"), "Default");
        assert_eq!(Profiles { last_used: None, ..profiles.clone() }.suggested(|_| false), "Profile 4");
        assert_eq!(Profiles::default().suggested(|_| false), DEFAULT_PROFILE);
        assert_eq!((profiles.name("Profile 4"), profiles.name("Profile 9")), ("Acme", "Profile 9"));
    }

    #[test]
    fn the_extension_is_found_by_its_folder() {
        let chrome = tempfile::tempdir().unwrap();
        let profile = chrome.path().join("Profile 4");
        assert_eq!(extension_in(&profile), None, "no such profile: it can't be told");
        std::fs::create_dir(&profile).unwrap();
        assert_eq!(extension_in(&profile), Some(false));
        std::fs::create_dir_all(profile.join("Extensions").join("another")).unwrap();
        assert_eq!(extension_in(&profile), Some(false));
        std::fs::create_dir(profile.join("Extensions").join(EXTENSION)).unwrap();
        assert_eq!(extension_in(&profile), Some(true));
        assert!(EXTENSION_URL.ends_with(EXTENSION) && TOKEN_URL.contains(EXTENSION));
    }

    #[test]
    fn chrome_opens_a_page_in_the_profile() {
        assert_eq!(open_args("Profile 4", TOKEN_URL), ["--profile-directory=Profile 4", TOKEN_URL]);
    }

    #[test]
    fn the_token_is_taken_alone_or_with_its_name() {
        for pasted in [
            "tok-1_a",
            " tok-1_a\n",
            "PLAYWRIGHT_MCP_EXTENSION_TOKEN=tok-1_a",
            "PLAYWRIGHT_MCP_EXTENSION_TOKEN = \"tok-1_a\"",
        ] {
            assert_eq!(token(pasted), "tok-1_a", "{pasted}");
        }
        assert_eq!(token("PLAYWRIGHT_MCP_EXTENSION_TOKEN="), "");
    }

    #[test]
    fn a_file_without_profiles_has_none() {
        for text in ["", "{", "{}", r#"{"profile": {}}"#, r#"{"profile": {"info_cache": 3}}"#] {
            assert_eq!(read_profiles(text.as_bytes()), Profiles::default(), "{text}");
        }
        // One used last that's gone isn't offered.
        let gone = read_profiles(br#"{"profile": {"info_cache": {"Default": {}}, "last_used": "Profile 9"}}"#);
        assert_eq!((gone.all.len(), gone.last_used), (1, None));
    }

    #[test]
    fn the_profile_is_set_changed_and_removed() {
        let (_, preset) = command();
        assert_eq!(profile(&preset), "Default");
        assert_eq!(with_profile(&preset, "Default"), preset);
        let set = with_profile(&preset, "Profile 4");
        assert_eq!(set.last().unwrap(), "--profile-dir-name=Profile 4");
        assert_eq!(profile(&set), "Profile 4");
        assert_eq!(with_profile(&set, "Default"), preset);

        // Typed as two words, or more than once: one is left, where the first was.
        let typed = words(&["--profile-dir-name", "Profile 1", "--extension", "--profile-dir-name=Profile 2"]);
        assert_eq!(profile(&typed), "Profile 2");
        assert_eq!(with_profile(&typed, "Profile 4"), words(&["--profile-dir-name=Profile 4", "--extension"]));
        assert_eq!(with_profile(&typed, "Default"), words(&["--extension"]));
        // Half typed, or another option.
        assert_eq!(profile(&words(&["--extension", "--profile-dir-name"])), "Default");
        assert_eq!(profile(&words(&["--profile-dir-names=x"])), "Default");
    }

    #[test]
    fn the_browser_is_known_by_its_arguments() {
        assert!(is(&command().1));
        assert!(is(&words(&["@playwright/mcp@latest", "--extension"])));
        // One with a browser of its own isn't the user's.
        assert!(!is(&words(&["@playwright/mcp@latest"])));
        assert!(!is(&words(&["@playwright/mcp-other", "--extension"])));
    }
}
