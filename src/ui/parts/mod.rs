//! The parts every screen is made of: what a row looks like selected, a sidebar's heading and rows,
//! tabs, properties, a page of settings, and the message box with its Send. A screen takes them from here and adds only
//! what's its own. The empty state (`ui::empty`) and the path in the top bar (`ui::breadcrumbs`) are
//! parts too.
//!
//! They take their sizes from `ui::sizes`: [`space`](super::sizes::space) between things,
//! [`Type`](super::sizes::Type) for text and [`RowHeight`](super::sizes::RowHeight) for rows.

mod message_box;
mod properties;
mod settings;
mod sidebar;
mod state;
mod tabs;

pub use message_box::{
    BoxState, PLACEHOLDER, REPLY_PLACEHOLDER, message_box, message_text, reply_text, send_button, send_keys,
};
pub use properties::{
    fact, fact_name, facts, named, preview_fact, property_column, property_list, property_row, property_row_of,
    property_section,
};
pub use settings::{
    SettingRow, path_text, settings_group, settings_heading, settings_line, settings_note, settings_page,
    settings_title,
};
pub use sidebar::{SidebarRow, heading_button, sidebar_heading, sidebar_note};
pub use state::{Selectable, drop_ring, muted_ink};
pub use tabs::{Segments, Tab, Tabs, tabs_that_fit, text_width, text_width_in};

#[cfg(test)]
mod tests {
    /// The shared parts keep to the spacing scale: no half steps, and no gap or inset in pixels of
    /// their own.
    #[test]
    fn the_shared_parts_have_no_half_steps() {
        let shared = |path: &std::path::Path| {
            path.parent().is_some_and(|dir| dir.ends_with("parts"))
                || path.ends_with("ui/empty.rs")
                || path.ends_with("ui/breadcrumbs.rs")
        };
        let gaps = ["gap", "p", "px", "py", "pt", "pb", "pl", "pr", "m", "mx", "my", "mt", "mb", "ml", "mr"];
        let mut problems = Vec::new();
        let mut read = 0;
        for path in crate::ui::sources().into_iter().filter(|path| shared(path)) {
            read += 1;
            let source = std::fs::read_to_string(&path).unwrap();
            let code = source.split("#[cfg(test)]").next().unwrap();
            for (number, line) in code.lines().enumerate() {
                let half = line.match_indices("p5()").any(|(at, _)| line[..at].ends_with(|c: char| c.is_ascii_digit()));
                let own = gaps.iter().any(|gap| line.contains(&format!(".{gap}(px(")));
                if half || own {
                    problems.push(format!("{}:{}: {}", path.display(), number + 1, line.trim()));
                }
            }
        }
        assert_eq!(read, 9, "a shared part moved: its file is no longer read here");
        assert!(problems.is_empty(), "spacing outside the scale:\n{}", problems.join("\n"));
    }
}
