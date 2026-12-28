//! The user's own Chrome as an MCP server: Playwright's
//! (<https://github.com/microsoft/playwright-mcp>), which reaches the tabs of
//! a running Chrome through Playwright's extension. This is the server the
//! settings offer to add; once added it's one like any other.
//!
//! Each thread's connection has tabs of its own there, in a tab group named
//! after the thread, and finds them again after a break.

/// What the server is called unless the user names it otherwise.
pub const NAME: &str = "browser";
/// The variable with the extension's token, which connects without asking the user in Chrome.
pub const TOKEN: &str = "PLAYWRIGHT_MCP_EXTENSION_TOKEN";
/// Where the user gets the extension.
pub const EXTENSION_URL: &str =
    "https://chromewebstore.google.com/detail/playwright-extension/mmlmfjhmonkocbjadbfplnigmagldckm";

const PACKAGE: &str = "@playwright/mcp";
/// The version tried with the extension (0.7.0) and with [`INIT`]: try both again before changing it.
const VERSION: &str = "0.0.88";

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_is_known_by_its_arguments() {
        assert!(is(&command().1));
        let args = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>();
        assert!(is(&args(&["@playwright/mcp@latest", "--extension"])));
        // One with a browser of its own isn't the user's.
        assert!(!is(&args(&["@playwright/mcp@latest"])));
        assert!(!is(&args(&["@playwright/mcp-other", "--extension"])));
    }
}
