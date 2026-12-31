//! The app's icons: Phosphor, one set, drawn alike (a 256 view box, filled
//! outlines of one weight) and sized only from [`IconSize`]. The app's mark
//! and the logos are the only other images (see [`crate::ui::assets`]).
//!
//! The SVGs are Phosphor's own, unchanged, in `assets/icons/phosphor/`. To use
//! another icon, copy its file there and name it in [`IconName`].

use gpui::{Styled as _, percentage};
use gpui_component::{Icon, IconNamed};

use crate::ui::sizes::IconSize;

/// An icon as an asset: the path it's asked for by, and its SVG.
type Asset = (&'static str, &'static [u8]);

/// Phosphor's SVG of this name.
macro_rules! phosphor {
    ($file:literal) => {
        include_bytes!(concat!("../../assets/icons/phosphor/", $file, ".svg")).as_slice()
    };
}

macro_rules! icon_names {
    ($($(#[$doc:meta])* $name:ident => $file:literal,)*) => {
        /// The icons the app draws, each with its Phosphor file.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum IconName {
            $($(#[$doc])* $name,)*
        }

        impl IconNamed for IconName {
            fn path(self) -> gpui::SharedString {
                match self {
                    $(Self::$name => concat!("icons/phosphor/", $file, ".svg").into(),)*
                }
            }
        }

        /// The app's own icons.
        const APP: &[Asset] = &[$((concat!("icons/phosphor/", $file, ".svg"), phosphor!($file)),)*];
    };
}

macro_rules! widget_icons {
    ($($name:literal => $file:literal,)*) => {
        const WIDGETS: &[Asset] = &[$((concat!("icons/", $name, ".svg"), phosphor!($file)),)*];
    };
}

icon_names! {
    /// The repo's app, as it runs.
    AppWindow => "app-window",
    Archive => "archive",
    ArchiveRestore => "box-arrow-up",
    ArrowDown => "arrow-down",
    ArrowLeft => "arrow-left",
    ArrowUp => "arrow-up",
    AtSign => "at",
    Bot => "robot",
    Brain => "brain",
    CalendarCheck => "calendar-check",
    CalendarDays => "calendar-blank",
    CalendarPlus => "calendar-plus",
    Chat => "chat",
    ChatOff => "chat-slash",
    ChatText => "chat-text",
    Chats => "chats",
    ChatsFill => "chats-fill",
    Check => "check",
    CheckCheck => "checks",
    ChevronDown => "caret-down",
    ChevronLeft => "caret-left",
    ChevronRight => "caret-right",
    ChevronUp => "caret-up",
    Circle => "circle",
    CircleAlert => "warning-circle",
    CircleCheck => "check-circle",
    CircleDashed => "circle-dashed",
    CircleDot => "radio-button",
    CircleEllipsis => "dots-three-circle",
    /// Under way: work in development, a running check.
    CircleHalf => "circle-half",
    CircleMinus => "minus-circle",
    CirclePause => "pause-circle",
    CircleSlash => "prohibit",
    CircleUser => "user-circle",
    CircleX => "x-circle",
    Clock => "clock",
    ClockForward => "clock-clockwise",
    CloudCheck => "cloud-check",
    Columns2 => "square-split-horizontal",
    Command => "terminal",
    Copy => "copy",
    CornerDownRight => "arrow-elbow-down-right",
    Cube => "cube",
    Download => "download-simple",
    Ellipsis => "dots-three",
    Expand => "arrows-out-simple",
    ExternalLink => "arrow-square-out",
    Eye => "eye",
    FastForward => "fast-forward",
    File => "file",
    FilePlus => "file-plus",
    FileText => "file-text",
    FileTextFill => "file-text-fill",
    FileTree => "tree-view",
    Folder => "folder",
    /// No repo.
    FolderDashed => "folder-dashed",
    FolderOpen => "folder-open",
    FolderPlus => "folder-plus",
    FoldVertical => "arrows-in-line-vertical",
    Gauge => "gauge",
    GitBranch => "git-branch",
    /// Phosphor's commit, turned upright by [`icon`].
    GitCommitVertical => "git-commit",
    /// What changed, between two trees.
    GitDiff => "git-diff",
    GitMerge => "git-merge",
    GitPullRequest => "git-pull-request",
    GitPullRequestFill => "git-pull-request-fill",
    Globe => "globe-simple",
    Graph => "graph",
    /// Held up by another ticket.
    Hand => "hand-palm",
    HardDrive => "hard-drive",
    History => "clock-counter-clockwise",
    Image => "image",
    Inbox => "tray",
    InboxFill => "tray-fill",
    Info => "info",
    Kanban => "kanban",
    KanbanFill => "kanban-fill",
    Keyboard => "keyboard",
    Link => "link-simple",
    ListChecks => "list-checks",
    ListFilter => "funnel-simple",
    Loader => "circle-notch",
    /// Private: it stays in Agent Hub.
    Lock => "lock",
    Mic => "microphone",
    Milestone => "flag-pennant",
    Minus => "minus",
    Palette => "palette",
    PanelLeft => "sidebar-simple",
    /// [`Self::PanelLeft`], mirrored by [`icon`].
    PanelRight => "sidebar-simple",
    Paperclip => "paperclip",
    Pause => "pause",
    PenNib => "pen-nib",
    Pencil => "pencil-simple",
    Play => "play",
    PlayFill => "play-fill",
    Plug => "plug",
    Plus => "plus",
    PlusMinus => "plus-minus",
    Question => "question",
    RefreshCw => "arrows-clockwise",
    Repo => "book-bookmark",
    RepoFill => "book-bookmark-fill",
    RotateCcw => "arrow-counter-clockwise",
    RotateCw => "arrow-clockwise",
    Rows2 => "square-split-vertical",
    Search => "magnifying-glass",
    /// Changes were requested: the work is back with its author.
    SentBack => "arrow-u-up-left",
    Settings => "gear-six",
    Shrink => "arrows-in-simple",
    Shuffle => "shuffle",
    SignalHigh => "cell-signal-full",
    /// The priorities, a bar more for each: of Phosphor's five steps the upper
    /// three, as the lower ones are specks at 14px.
    SignalLow => "cell-signal-medium",
    SignalMedium => "cell-signal-high",
    SlidersHorizontal => "sliders-horizontal",
    Sparkles => "sparkle",
    Square => "square",
    SquareCheck => "check-square",
    SquarePen => "note-pencil",
    Stop => "stop",
    Tag => "tag",
    Terminal => "terminal-window",
    TextQuote => "quotes",
    Timer => "timer",
    Trash => "trash",
    Tree => "tree-structure",
    Triage => "arrows-split",
    TriangleAlert => "warning",
    User => "user",
    UserPlus => "user-plus",
    Video => "video-camera",
    Wrench => "wrench",
    X => "x",
}

// The icons gpui-component's widgets ask for by a name of their own (Lucide's): every one its
// sources name, drawn by us or not, so none of them can bring in another set.
widget_icons! {
    "arrow-down" => "arrow-down",
    "asterisk" => "asterisk-simple",
    "ban" => "prohibit",
    "calendar" => "calendar-blank",
    "case-sensitive" => "text-aa",
    "check" => "check",
    "chevron-down" => "caret-down",
    "chevron-left" => "caret-left",
    "chevron-right" => "caret-right",
    "chevron-up" => "caret-up",
    "chevrons-up-down" => "caret-up-down",
    "circle-check" => "check-circle",
    "circle-x" => "x-circle",
    "close" => "x",
    "copy" => "copy",
    "ellipsis" => "dots-three",
    "external-link" => "arrow-square-out",
    "eye" => "eye",
    "eye-off" => "eye-slash",
    "inbox" => "tray",
    "info" => "info",
    "inspector" => "crosshair-simple",
    "loader" => "circle-notch",
    "maximize" => "corners-out",
    "mic" => "microphone",
    "minimize" => "corners-in",
    "minus" => "minus",
    "panel-bottom" => "square-half-bottom",
    "panel-bottom-open" => "square-half-bottom",
    "panel-left" => "sidebar-simple",
    "panel-left-close" => "sidebar-simple",
    "panel-left-open" => "sidebar-simple",
    "panel-right" => "sidebar-simple",
    "panel-right-close" => "sidebar-simple",
    "panel-right-open" => "sidebar-simple",
    "plus" => "plus",
    "refresh-cw" => "arrows-clockwise",
    "replace" => "swap",
    "search" => "magnifying-glass",
    "sort-ascending" => "sort-ascending",
    "sort-descending" => "sort-descending",
    "square" => "stop",
    "star" => "star",
    "star-fill" => "star-fill",
    "triangle-alert" => "warning",
    "undo-2" => "arrow-u-up-left",
    "user" => "user",
    "window-close" => "x",
    "window-maximize" => "arrows-out-simple",
    "window-minimize" => "minus",
    "window-restore" => "arrows-in-simple",
}

/// The SVG of the icon at `path`, the app's or a widget's.
pub fn load(path: &str) -> Option<&'static [u8]> {
    APP.iter().chain(WIDGETS).find(|(name, _)| *name == path).map(|(_, svg)| *svg)
}

/// The paths of every icon.
pub fn paths() -> impl Iterator<Item = &'static str> {
    APP.iter().chain(WIDGETS).map(|(path, _)| *path)
}

/// The icon `name` at a step of the icon scale.
pub fn icon(name: IconName, size: IconSize) -> Icon {
    let icon = Icon::new(name).size(size.px());
    // Phosphor draws these one way only.
    match name {
        IconName::GitCommitVertical => icon.rotate(percentage(0.25)),
        IconName::PanelRight => icon.rotate(percentage(0.5)),
        _ => icon,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::*;

    /// `ChevronsUpDown` as the path a widget asks for it by, `icons/chevrons-up-down.svg`.
    fn widget_path(name: &str) -> String {
        // Words and numbers apart: `Undo2` is `undo-2`.
        let mut file = String::new();
        for c in name.chars() {
            if !file.is_empty() && (c.is_ascii_uppercase() || c.is_ascii_digit()) {
                file.push('-');
            }
            file.push(c.to_ascii_lowercase());
        }
        format!("icons/{file}.svg")
    }

    /// The names in `source` after each `IconName::`, without its comments and tests.
    fn names(source: &str) -> BTreeSet<String> {
        let code = source.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
        code.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split("IconName::").skip(1))
            .map(|rest| rest.chars().take_while(char::is_ascii_alphanumeric).collect::<String>())
            // Not a function, such as `IconName::path`.
            .filter(|name| name.starts_with(|c: char| c.is_ascii_uppercase()))
            .collect()
    }

    fn rust_files(folder: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    /// The sources of gpui-component, as this build has it.
    fn component_sources() -> Vec<PathBuf> {
        let output = std::process::Command::new(env!("CARGO"))
            .args(["metadata", "--format-version", "1", "--locked"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let manifest = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| package["name"] == "gpui-component")
            .and_then(|package| package["manifest_path"].as_str())
            .unwrap();
        let mut files = Vec::new();
        rust_files(&Path::new(manifest).with_file_name("src"), &mut files);
        files
    }

    /// Every icon is Phosphor's, drawn like the rest, and the folder has no
    /// other: only the rail and the App tab's play have filled ones.
    #[test]
    fn every_icon_is_drawn_like_the_set() {
        let mut problems = Vec::new();
        for (path, svg) in APP.iter().chain(WIDGETS) {
            let svg = std::str::from_utf8(svg).unwrap();
            if !svg.contains(r#"viewBox="0 0 256 256" fill="currentColor""#) || svg.contains("stroke") {
                problems.push(format!("{path} isn't drawn like Phosphor's icons"));
            }
        }
        let used: BTreeSet<&[u8]> = APP.iter().chain(WIDGETS).map(|(_, svg)| *svg).collect();
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons/phosphor");
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "svg")
                && !used.contains(std::fs::read(&path).unwrap().as_slice())
            {
                problems.push(format!("{} isn't used", path.display()));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// Nothing in the UI draws an image outside the set but the app's mark and
    /// the logos, and filled icons are the rail's and the App tab's play.
    #[test]
    fn the_ui_uses_one_icon_set() {
        let mut problems = Vec::new();
        for path in crate::ui::sources() {
            if path.ends_with("icons.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for (number, line) in source.lines().enumerate() {
                let at = || format!("{}:{}", path.display(), number + 1);
                if line.contains("Icon::empty()") && !path.ends_with("assets.rs") {
                    problems.push(format!("{}: an image outside the icon set", at()));
                }
                if line.contains("gpui_component::IconName")
                    || line.contains("gpui_kit_assets")
                    || line.contains("IconName as ")
                {
                    problems.push(format!("{}: use crate::ui::icons::IconName", at()));
                }
                let may_fill = |name: &str| {
                    path.ends_with("ui/sidebar.rs") || (path.ends_with("ui/app_panel.rs") && name == "PlayFill")
                };
                if names(line).iter().any(|name| name.ends_with("Fill") && !may_fill(name)) {
                    problems.push(format!("{}: only the rail's open section and the App tab's play are filled", at()));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// gpui-component's widgets get an icon of the set for each one they ask for.
    #[test]
    fn the_widgets_use_the_same_set() {
        let mut asked = BTreeSet::new();
        for path in component_sources() {
            asked.extend(names(&std::fs::read_to_string(path).unwrap()));
        }
        assert!(asked.contains("ChevronDown"), "{asked:?}");
        let missing: Vec<_> = asked.iter().map(|name| widget_path(name)).filter(|path| load(path).is_none()).collect();
        assert!(missing.is_empty(), "add these to widget_icons!: {missing:?}");
        let asked: BTreeSet<_> = asked.iter().map(|name| widget_path(name)).collect();
        let unasked: Vec<_> = WIDGETS.iter().filter(|(path, _)| !asked.contains(*path)).collect();
        assert!(
            unasked.is_empty(),
            "no widget asks for {:?}",
            unasked.iter().map(|(path, _)| path).collect::<Vec<_>>()
        );
    }
}
