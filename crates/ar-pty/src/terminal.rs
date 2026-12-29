//! A terminal's screen: the output of a program in a pseudo-terminal parsed
//! as a terminal would (`alacritty_terminal`'s parser and grid: colours,
//! cursor movement, the alternate screen, a scrollback), with what a view
//! needs of it: its cells to draw, scrolling, selecting and copying, finding
//! text, and its recent lines as plain text.
//!
//! It only keeps the screen: what the program writes is fed to it, and what
//! it answers (a cursor position asked for, say) is handed back to be
//! written to the program.

use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Row, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor};

/// The most matches a search marks.
const MOST_MATCHES: usize = 10_000;
/// The lines kept above a match brought into view, which the search's bar floats over.
const CLEAR_LINES: usize = 3;

/// A colour as the program asked for it, for the view to take from its theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    /// The terminal's text colour.
    Foreground,
    /// The terminal's background.
    Background,
    /// One of the 256 colours: the 16 named ones, the colour cube, the greys.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// How a cell's text is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub dim: bool,
}

/// Whether a cell is in a match of the search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Found {
    #[default]
    No,
    Match,
    /// In the match the search is at.
    Current,
}

/// One cell of the screen, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// Its character and those combined with it; empty for the second half
    /// of a wide character, and for what's hidden.
    pub text: String,
    pub fg: Paint,
    pub bg: Paint,
    pub look: Look,
    /// It's a wide character, taking this cell and the next.
    pub wide: bool,
    pub selected: bool,
    pub found: Found,
}

/// How the cursor is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorLook {
    Block,
    Underline,
    Beam,
    HollowBlock,
}

/// Where the cursor is on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
    pub look: CursorLook,
    /// It's on a wide character.
    pub wide: bool,
}

/// What's on the screen, as a view draws it: its rows of cells, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub rows: Vec<Vec<Cell>>,
    /// Where the cursor is, unless it's hidden or scrolled out of sight.
    pub cursor: Option<Cursor>,
    /// How many lines up the scrollback it's scrolled (0 at the end).
    pub scrolled: usize,
    /// How many lines the scrollback holds.
    pub history: usize,
}

/// What feeding output to the terminal gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fed {
    /// The terminal's answers to the program's questions, to write to it.
    pub reply: Vec<u8>,
    /// Text the program asked to copy to the clipboard.
    pub copy: Option<String>,
    /// Whether its title changed.
    pub titled: bool,
}

/// A size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: usize,
    pub rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// What the terminal tells, collected as it parses.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Event>>>);

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(event);
    }
}

/// How a selection grows from where it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selecting {
    /// Character by character.
    Characters,
    /// Word by word (a double click).
    Words,
    /// Line by line (a triple click).
    Lines,
}

/// The command a terminal starts with, shown before its output but not part of it.
struct Command {
    /// What was written for it.
    written: Vec<u8>,
    /// Its lines, as the terminal reads back.
    lines: Vec<String>,
    /// Its rows at the width they were last laid out for.
    rows: Vec<Row<GridCell>>,
    columns: usize,
    /// Whether it's still at the top: a program can clear it or write over it.
    shown: bool,
}

/// A terminal's screen and scrollback.
pub struct Terminal {
    term: Term<Events>,
    parser: Processor,
    events: Events,
    size: Size,
    title: Option<String>,
    /// The search's matches, in order, and which one it's at.
    matches: Vec<RangeInclusive<Point>>,
    current: usize,
    /// How many lines the scrollback keeps.
    scrollback: usize,
    command: Option<Command>,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal").field("size", &self.size).field("title", &self.title).finish_non_exhaustive()
    }
}

impl Terminal {
    /// An empty terminal of `size`, keeping `scrollback` lines that scroll off it.
    pub fn new(size: Size, scrollback: usize) -> Self {
        let size = Size { columns: size.columns.max(2), rows: size.rows.max(1) };
        let events = Events::default();
        let config = Config { scrolling_history: scrollback, ..Config::default() };
        Self {
            term: Term::new(config, &size, events.clone()),
            parser: Processor::new(),
            events,
            size,
            title: None,
            matches: Vec::new(),
            current: 0,
            scrollback,
            command: None,
        }
    }

    /// Starts it with `$ command`, in full, as a shell shows what was typed: before any output,
    /// which goes on the line below. It stays first when the scrollback drops its oldest lines,
    /// and isn't in [`Self::text`].
    pub fn start_with(&mut self, command: &str) {
        let command = command.trim_end().replace("\r\n", "\n").replace('\t', "    ");
        // Only its text: an escape in it is the command's, not this terminal's.
        let text: String = command.chars().filter(|ch| *ch == '\n' || !ch.is_control()).collect();
        let written = format!("$ {}", text.replace('\n', "\r\n")).into_bytes();
        self.parser.advance(&mut self.term, &written);
        self.parser.advance(&mut self.term, b"\r\n");
        let lines = self.read_lines(text.split('\n').count());
        self.command = Some(Command { written, lines, rows: Vec::new(), columns: 0, shown: true });
        self.keep_command();
    }

    /// Puts the command back on the first lines when a full scrollback dropped it, in place of
    /// the oldest output, unless the program had removed it.
    fn keep_command(&mut self) {
        // The whole-screen programs' screen has no scrollback: the output is under it.
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let Some(mut command) = self.command.take() else { return };
        let history = self.term.grid().history_size();
        if command.shown && history > 0 && history >= self.scrollback {
            let columns = self.size.columns;
            if command.columns != columns {
                command.rows = laid_out(&command.written, columns);
                command.columns = columns;
            }
            let top = self.term.topmost_line();
            let grid = self.term.grid_mut();
            for (index, row) in command.rows.iter().take(history).enumerate() {
                grid[top + index] = row.clone();
            }
        } else {
            command.shown = self.read_lines(command.lines.len()) == command.lines;
        }
        self.command = Some(command);
    }

    /// Parses what the program wrote.
    pub fn feed(&mut self, bytes: &[u8]) -> Fed {
        let history = self.term.grid().history_size();
        self.parser.advance(&mut self.term, bytes);
        // The matches go up with their lines; past a full scrollback, until they're found again.
        let scrolled = self.term.grid().history_size().saturating_sub(history);
        for found in &mut self.matches {
            *found = up(*found.start(), scrolled)..=up(*found.end(), scrolled);
        }
        self.keep_command();
        let events = std::mem::take(&mut *self.events.0.lock().unwrap_or_else(PoisonError::into_inner));
        let mut fed = Fed::default();
        for event in events {
            match event {
                Event::PtyWrite(text) => fed.reply.extend_from_slice(text.as_bytes()),
                Event::Title(title) => {
                    fed.titled |= self.title.as_ref() != Some(&title);
                    self.title = Some(title);
                }
                Event::ResetTitle => fed.titled |= self.title.take().is_some(),
                Event::ClipboardStore(_, text) => fed.copy = Some(text),
                Event::TextAreaSizeRequest(answer) => {
                    let size = alacritty_terminal::event::WindowSize {
                        num_lines: u16::try_from(self.size.rows).unwrap_or(u16::MAX),
                        num_cols: u16::try_from(self.size.columns).unwrap_or(u16::MAX),
                        cell_width: 8,
                        cell_height: 16,
                    };
                    fed.reply.extend_from_slice(answer(size).as_bytes());
                }
                // Reading the clipboard or the palette isn't offered to programs.
                _ => {}
            }
        }
        fed
    }

    /// The title the program gave the terminal, if it did.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Makes it `size`, rewrapping its lines; whether it changed.
    pub fn resize(&mut self, size: Size) -> bool {
        let size = Size { columns: size.columns.max(2), rows: size.rows.max(1) };
        if size == self.size {
            return false;
        }
        let had_history = self.term.grid().history_size() > 0;
        self.size = size;
        self.term.resize(size);
        // Rewrapping keeps the cursor's line where it was, which pushes the first lines out of
        // sight over an empty rest of the screen: those of a command stay in sight.
        if self.command.is_some() && !had_history && !self.term.mode().contains(TermMode::ALT_SCREEN) {
            let cursor = self.term.grid().cursor.point.line;
            let last = (cursor.0..i32::try_from(size.rows).unwrap_or(i32::MAX))
                .rev()
                .find(|line| *line == cursor.0 || !self.term.grid()[Line(*line)].is_clear())
                .unwrap_or(cursor.0);
            let blank = size.rows.saturating_sub(usize::try_from(last).unwrap_or(0) + 1);
            let back = blank.min(self.term.grid().history_size());
            if back > 0 {
                self.term.resize(Size { rows: size.rows + back, ..size });
                self.term.resize(size);
            }
        }
        self.matches.clear();
        self.keep_command();
        true
    }

    /// Whether the program asked for application cursor keys.
    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether the program wants pastes in brackets.
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Whether the wheel should move the program's cursor rather than the
    /// scrollback: a full-screen program on the alternate screen, which has none.
    pub fn wheel_as_arrows(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
    }

    /// Scrolls the view `lines` up the scrollback (down with fewer than 0).
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    /// Back to the end of the output.
    pub fn scroll_to_end(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// How many lines up the scrollback the view is.
    pub fn scrolled(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// The point at `column` of `row` on the screen as it's scrolled.
    fn point(&self, column: usize, row: usize) -> Point {
        let row = i32::try_from(row.min(self.size.rows - 1)).unwrap_or(0);
        let offset = i32::try_from(self.scrolled()).unwrap_or(0);
        Point::new(Line(row - offset), Column(column.min(self.size.columns - 1)))
    }

    /// Starts a selection at `column` of `row`, on the right half of the
    /// cell when `right`.
    pub fn select(&mut self, column: usize, row: usize, right: bool, how: Selecting) {
        let kind = match how {
            Selecting::Characters => SelectionType::Simple,
            Selecting::Words => SelectionType::Semantic,
            Selecting::Lines => SelectionType::Lines,
        };
        let side = if right { Side::Right } else { Side::Left };
        self.term.selection = Some(Selection::new(kind, self.point(column, row), side));
    }

    /// Takes the selection to `column` of `row`.
    pub fn extend_selection(&mut self, column: usize, row: usize, right: bool) {
        let point = self.point(column, row);
        let side = if right { Side::Right } else { Side::Left };
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Selects everything, the scrollback too.
    pub fn select_all(&mut self) {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// The selected text, if anything's selected.
    pub fn selected_text(&self) -> Option<String> {
        let text = self.term.selection_to_string()?;
        let text = text.trim_end_matches('\n');
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// Finds `query` (as typed, not a pattern; case doesn't count unless it
    /// has capitals), marking its matches, and goes to the last; how many.
    pub fn find(&mut self, query: &str) -> usize {
        self.matches.clear();
        if query.is_empty() {
            return 0;
        }
        let Ok(mut regex) = RegexSearch::new(&escape(query)) else { return 0 };
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.matches =
            RegexIter::new(start, end, Direction::Right, &self.term, &mut regex).take(MOST_MATCHES).collect();
        self.current = self.matches.len().saturating_sub(1);
        self.matches.len()
    }

    /// Finds `query` again after the output or the size changed, staying at the match it's at.
    pub fn find_again(&mut self, query: &str) {
        let (count, current) = self.matches();
        let found = self.find(query);
        if count > 0 {
            self.current = current.min(found.saturating_sub(1));
        }
    }

    /// How many matches the search found, and which it's at.
    pub fn matches(&self) -> (usize, usize) {
        (self.matches.len(), self.current)
    }

    /// Goes `by` matches on (or back), around, bringing it into view.
    pub fn step_match(&mut self, by: isize) {
        if self.matches.is_empty() {
            return;
        }
        let count = self.matches.len().cast_signed();
        self.current = (self.current.cast_signed() + by).rem_euclid(count).cast_unsigned();
        self.show_match();
    }

    /// Brings the match the search is at into view.
    pub fn show_match(&mut self) {
        if let Some(found) = self.matches.get(self.current) {
            self.term.scroll_to_point(*found.start());
            self.scroll(i32::try_from(self.covered_lines()).unwrap_or(0));
        }
    }

    /// How many lines the match the search is at is short of being clear of the bar over the top.
    fn covered_lines(&self) -> usize {
        let Some(found) = self.matches.get(self.current) else { return 0 };
        let row = found.start().line.0 + i32::try_from(self.scrolled()).unwrap_or(0);
        usize::try_from(row).map_or(0, |row| CLEAR_LINES.saturating_sub(row))
    }

    /// How many lines to draw the screen further down, for a match so near the start that
    /// scrolling can't bring it clear of the search's bar.
    pub fn lines_above(&self) -> usize {
        if self.scrolled() == self.term.grid().history_size() { self.covered_lines() } else { 0 }
    }

    /// What's on the screen, as scrolled; `focused` draws the cursor solid.
    pub fn screen(&self, focused: bool) -> Screen {
        let grid = self.term.grid();
        let colors = self.term.colors();
        let offset = grid.display_offset();
        let selection = self.term.selection.as_ref().and_then(|selection| selection.to_range(&self.term));
        let top = Line(-i32::try_from(offset).unwrap_or(0));
        let bottom = top + self.size.rows - 1;
        // The matches in sight, by where they start.
        let visible: Vec<(usize, &RangeInclusive<Point>)> = self
            .matches
            .iter()
            .enumerate()
            .filter(|(_, found)| found.end().line >= top && found.start().line <= bottom)
            .collect();
        let resolve = |color: Color| match color {
            Color::Spec(rgb) => Paint::Rgb(rgb.r, rgb.g, rgb.b),
            Color::Indexed(index) => match colors[usize::from(index)] {
                Some(rgb) => Paint::Rgb(rgb.r, rgb.g, rgb.b),
                None => Paint::Indexed(index),
            },
            Color::Named(named) => match colors[named as usize] {
                Some(rgb) => Paint::Rgb(rgb.r, rgb.g, rgb.b),
                None => named_paint(named),
            },
        };
        let mut rows = Vec::with_capacity(self.size.rows);
        for row in 0..self.size.rows {
            let line = top + row;
            let cells = &grid[line];
            let mut drawn = Vec::with_capacity(self.size.columns);
            for column in 0..self.size.columns {
                let point = Point::new(line, Column(column));
                let cell: &GridCell = &cells[Column(column)];
                let flags = cell.flags;
                let (mut fg, mut bg) = (resolve(cell.fg), resolve(cell.bg));
                if flags.contains(Flags::BOLD) && matches!(fg, Paint::Indexed(index) if index < 8) {
                    // Bold text in one of the eight colours shows in its bright one, as in xterm.
                    if let Paint::Indexed(index) = fg {
                        fg = Paint::Indexed(index + 8);
                    }
                }
                if flags.contains(Flags::INVERSE) {
                    (fg, bg) = (bg, fg);
                }
                let hidden =
                    flags.intersects(Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                let mut text = String::new();
                if !hidden && cell.c != ' ' {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().into_iter().flatten());
                }
                let found = match visible.iter().find(|(_, found)| found.contains(&point)) {
                    Some((index, _)) if *index == self.current => Found::Current,
                    Some(_) => Found::Match,
                    None => Found::No,
                };
                drawn.push(Cell {
                    text,
                    fg,
                    bg,
                    look: Look {
                        bold: flags.contains(Flags::BOLD),
                        italic: flags.contains(Flags::ITALIC),
                        underline: flags.intersects(Flags::ALL_UNDERLINES),
                        strike: flags.contains(Flags::STRIKEOUT),
                        dim: flags.contains(Flags::DIM),
                    },
                    wide: flags.contains(Flags::WIDE_CHAR),
                    selected: selection.as_ref().is_some_and(|range| range.contains(point)),
                    found,
                });
            }
            rows.push(drawn);
        }
        let cursor = self.cursor(focused, top, bottom);
        Screen { rows, cursor, scrolled: offset, history: grid.history_size() }
    }

    fn cursor(&self, focused: bool, top: Line, bottom: Line) -> Option<Cursor> {
        if !self.term.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let grid = self.term.grid();
        let mut point = grid.cursor.point;
        if grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
            point.column -= 1;
        }
        if point.line < top || point.line > bottom {
            return None;
        }
        let look = match self.term.cursor_style().shape {
            CursorShape::Hidden => return None,
            _ if !focused => CursorLook::HollowBlock,
            CursorShape::Block => CursorLook::Block,
            CursorShape::Underline => CursorLook::Underline,
            CursorShape::Beam => CursorLook::Beam,
            CursorShape::HollowBlock => CursorLook::HollowBlock,
        };
        Some(Cursor {
            row: usize::try_from((point.line - top.0).0).unwrap_or(0),
            column: point.column.0,
            look,
            wide: grid[point].flags.contains(Flags::WIDE_CHAR),
        })
    }

    /// Its last `count` lines (scrollback first), as plain text: wrapped
    /// lines joined, trailing spaces and the empty lines at the end left out.
    pub fn lines(&self, count: usize) -> Vec<String> {
        let mut lines = self.all_lines();
        let skip = lines.len().saturating_sub(count);
        lines.split_off(skip)
    }

    /// The lines on the screen as scrolled, top to bottom, as plain text
    /// with trailing spaces left out.
    pub fn visible_lines(&self) -> Vec<String> {
        let grid = self.term.grid();
        let top = -i32::try_from(grid.display_offset()).unwrap_or(0);
        (0..self.size.rows)
            .map(|row| {
                let cells = &grid[Line(top) + row];
                let mut text = String::new();
                for column in 0..self.size.columns {
                    let cell = &cells[Column(column)];
                    if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                        text.push(cell.c);
                    }
                }
                text.truncate(text.trim_end().len());
                text
            })
            .collect()
    }

    /// All of the output in it, scrollback first, as plain text, without the command it starts with.
    pub fn text(&self) -> String {
        let command = self.command.as_ref().filter(|command| command.shown).map_or(0, |command| command.lines.len());
        self.all_lines().into_iter().skip(command).collect::<Vec<_>>().join("\n")
    }

    fn all_lines(&self) -> Vec<String> {
        let mut lines = self.read_lines(usize::MAX);
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    /// Its first `most` lines, scrollback first: wrapped lines joined, trailing spaces left out.
    fn read_lines(&self, most: usize) -> Vec<String> {
        let grid = self.term.grid();
        let mut lines: Vec<String> = Vec::new();
        let mut joining = false;
        let mut line = self.term.topmost_line();
        while line <= self.term.bottommost_line() && (joining || lines.len() < most) {
            let row = &grid[line];
            let mut text = String::new();
            for column in 0..self.size.columns {
                let cell = &row[Column(column)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
                text.extend(cell.zerowidth().into_iter().flatten());
            }
            let wraps = row[self.term.last_column()].flags.contains(Flags::WRAPLINE);
            match lines.last_mut() {
                Some(last) if joining => last.push_str(&text),
                _ => lines.push(text),
            }
            if !wraps && let Some(last) = lines.last_mut() {
                last.truncate(last.trim_end().len());
            }
            joining = wraps;
            line += 1;
        }
        lines
    }
}

/// `point`, `lines` further up.
fn up(point: Point, lines: usize) -> Point {
    Point::new(point.line - lines, point.column)
}

/// The rows `written` takes in a terminal `columns` wide.
fn laid_out(written: &[u8], columns: usize) -> Vec<Row<GridCell>> {
    let lines = written.split(|byte| *byte == b'\n').count();
    // As if each byte were a wide character, one column short of the edge.
    let rows = lines + (written.len() * 2).div_ceil(columns.saturating_sub(1).max(1));
    let size = Size { columns, rows };
    let mut term = Term::new(Config { scrolling_history: 0, ..Config::default() }, &size, Events::default());
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, written);
    let last = term.grid().cursor.point.line;
    (0..=last.0).map(|line| term.grid()[Line(line)].clone()).collect()
}

/// A named colour as a [`Paint`]: the first sixteen by number, the dim ones
/// as their colour, the rest as the terminal's text or background.
fn named_paint(named: NamedColor) -> Paint {
    let index = named as usize;
    if let Ok(index @ 0..16) = u8::try_from(index) {
        return Paint::Indexed(index);
    }
    match named {
        NamedColor::Background => Paint::Background,
        NamedColor::DimBlack
        | NamedColor::DimRed
        | NamedColor::DimGreen
        | NamedColor::DimYellow
        | NamedColor::DimBlue
        | NamedColor::DimMagenta
        | NamedColor::DimCyan
        | NamedColor::DimWhite => Paint::Indexed(u8::try_from(index - NamedColor::DimBlack as usize).unwrap_or(7)),
        _ => Paint::Foreground,
    }
}

/// `text` as a pattern that matches it literally.
fn escape(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len());
    for ch in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(ch) {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(output: &str) -> Terminal {
        let mut terminal = Terminal::new(Size { columns: 20, rows: 4 }, 100);
        terminal.feed(output.as_bytes());
        terminal
    }

    #[test]
    fn keeps_colours_and_styles() {
        let terminal = terminal("\x1b[31mred\x1b[0m \x1b[1;38;2;1;2;3mrgb\x1b[0m\r\n\x1b[7mrev\x1b[0m");
        let screen = terminal.screen(true);
        let first = &screen.rows[0];
        assert_eq!(first[0].text, "r");
        assert_eq!(first[0].fg, Paint::Indexed(1));
        assert_eq!(first[3].fg, Paint::Foreground);
        assert_eq!(first[4].fg, Paint::Rgb(1, 2, 3));
        assert!(first[4].look.bold);
        let second = &screen.rows[1];
        assert_eq!((second[0].fg, second[0].bg), (Paint::Background, Paint::Foreground));
        let cursor = screen.cursor.unwrap();
        assert_eq!((cursor.row, cursor.column, cursor.look), (1, 3, CursorLook::Block));
        assert_eq!(terminal.screen(false).cursor.unwrap().look, CursorLook::HollowBlock);
    }

    #[test]
    fn carriage_returns_and_erasing_overwrite() {
        let terminal = terminal("50%\r100%\r\nabc\x1b[2K\rdone");
        assert_eq!(terminal.lines(10), ["100%", "done"]);
    }

    #[test]
    fn scrolls_back_and_keeps_wrapped_lines_whole() {
        let mut terminal = terminal("");
        for number in 1..=10 {
            terminal.feed(format!("line {number}\r\n").as_bytes());
        }
        terminal.feed(b"a long line that wraps around the screen");
        assert_eq!(terminal.lines(2), ["line 10", "a long line that wraps around the screen"]);
        assert_eq!(terminal.screen(true).scrolled, 0);
        terminal.scroll(3);
        assert_eq!(terminal.visible_lines(), ["line 6", "line 7", "line 8", "line 9"]);
        let screen = terminal.screen(true);
        assert_eq!(screen.scrolled, 3);
        assert_eq!(screen.rows[0][5].text, "6");
        assert!(screen.cursor.is_none(), "the cursor is out of sight");
        terminal.scroll_to_end();
        assert_eq!(terminal.scrolled(), 0);
    }

    #[test]
    fn answers_questions_and_takes_titles() {
        let mut terminal = terminal("abc");
        let fed = terminal.feed(b"\x1b[6n\x1b]0;my title\x07");
        assert_eq!(fed.reply, b"\x1b[1;4R");
        assert!(fed.titled);
        assert_eq!(terminal.title(), Some("my title"));
    }

    #[test]
    fn selects_and_copies() {
        let mut terminal = terminal("hello world\r\nsecond line");
        terminal.select(6, 0, false, Selecting::Characters);
        terminal.extend_selection(5, 1, true);
        assert_eq!(terminal.selected_text().as_deref(), Some("world\nsecond"));
        assert!(terminal.screen(true).rows[0][6].selected);
        terminal.select(1, 1, false, Selecting::Words);
        assert_eq!(terminal.selected_text().as_deref(), Some("second"));
        terminal.select_all();
        assert_eq!(terminal.selected_text().as_deref(), Some("hello world\nsecond line"));
        terminal.clear_selection();
        assert_eq!(terminal.selected_text(), None);
    }

    #[test]
    fn finds_text_literally() {
        let mut terminal = terminal("a.b axb\r\nA.B");
        assert_eq!(terminal.find("a.b"), 2);
        assert_eq!(terminal.matches(), (2, 1));
        let screen = terminal.screen(true);
        assert_eq!(screen.rows[0][0].found, Found::Match);
        assert_eq!(screen.rows[0][4].found, Found::No);
        assert_eq!(screen.rows[1][0].found, Found::Current);
        terminal.step_match(1);
        assert_eq!(terminal.matches(), (2, 0));
        // The first line can't scroll clear of the bar over it.
        assert_eq!(terminal.lines_above(), 3);
        assert_eq!(terminal.find("A.B"), 1);
        assert_eq!(terminal.lines_above(), 2);
        assert_eq!(terminal.find(""), 0);
        assert_eq!(terminal.lines_above(), 0);
    }

    fn started(command: &str, size: Size, scrollback: usize) -> Terminal {
        let mut terminal = Terminal::new(size, scrollback);
        terminal.start_with(command);
        terminal
    }

    #[test]
    fn a_command_is_the_first_line_but_not_output() {
        let mut terminal = started("npm run dev", Size { columns: 20, rows: 4 }, 100);
        assert_eq!(terminal.text(), "");
        terminal.feed(b"ready\r\nnpm notice\r\n");
        assert_eq!(terminal.visible_lines(), ["$ npm run dev", "ready", "npm notice", ""]);
        assert_eq!(terminal.text(), "ready\nnpm notice");
        assert_eq!(terminal.find("npm"), 2);
        terminal.select(0, 0, false, Selecting::Lines);
        assert_eq!(terminal.selected_text().as_deref(), Some("$ npm run dev"));
        // It scrolls away with the output.
        terminal.feed(b"one\r\ntwo\r\n");
        assert_eq!(terminal.visible_lines()[0], "npm notice");
        assert_eq!(terminal.lines(10)[0], "$ npm run dev");
    }

    #[test]
    fn a_command_wraps_and_stays_in_sight_when_narrowed() {
        let mut terminal = started("cargo test --workspace\n\techo \x1b[31mdone", Size { columns: 40, rows: 6 }, 100);
        terminal.feed(b"ok");
        assert_eq!(terminal.visible_lines()[..3], ["$ cargo test --workspace", "    echo [31mdone", "ok"]);
        terminal.resize(Size { columns: 12, rows: 6 });
        assert_eq!(terminal.visible_lines()[0], "$ cargo test");
        assert_eq!(terminal.scrolled(), 0);
        assert_eq!(terminal.text(), "ok");
        terminal.resize(Size { columns: 40, rows: 6 });
        assert_eq!(terminal.visible_lines()[..3], ["$ cargo test --workspace", "    echo [31mdone", "ok"]);
    }

    #[test]
    fn a_command_stays_first_when_old_output_is_dropped() {
        let mut terminal = started("a long command here", Size { columns: 10, rows: 3 }, 5);
        for number in 1..=20 {
            terminal.feed(format!("line {number}\r\n").as_bytes());
        }
        let first = |terminal: &Terminal| terminal.lines(100)[..2].to_vec();
        assert_eq!(first(&terminal), ["$ a long command here", "line 17"]);
        assert_eq!(terminal.text(), "line 17\nline 18\nline 19\nline 20");
        // Once, also when the lines came all together, and at another width.
        terminal.feed("more\r\n".repeat(30).as_bytes());
        assert_eq!(terminal.lines(100).iter().filter(|line| line.contains("command")).count(), 1);
        terminal.resize(Size { columns: 30, rows: 3 });
        terminal.feed("more\r\n".repeat(30).as_bytes());
        assert_eq!(first(&terminal), ["$ a long command here", "more"]);
    }

    #[test]
    fn a_program_can_clear_the_command() {
        let mut terminal = started("watch ls", Size { columns: 20, rows: 3 }, 5);
        terminal.feed(b"\x1b[?1049hfull screen");
        assert_eq!(terminal.text(), "full screen");
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(terminal.lines(5), ["$ watch ls"]);
        terminal.feed(b"\x1b[H\x1b[2J\x1b[3Jfresh\r\n");
        assert_eq!(terminal.text(), "fresh");
        terminal.feed("more\r\n".repeat(30).as_bytes());
        assert!(terminal.lines(100).iter().all(|line| line == "more"));
    }

    #[test]
    fn matches_follow_the_output() {
        let mut terminal = terminal("hit\r\nhit\r\n");
        assert_eq!(terminal.find("hit"), 2);
        terminal.step_match(1);
        terminal.feed(b"one\r\ntwo\r\nhit\r\n");
        terminal.scroll(10);
        assert_eq!(terminal.screen(true).rows[0][0].found, Found::Current);
        terminal.find_again("hit");
        assert_eq!(terminal.matches(), (3, 0));
    }

    #[test]
    fn resizing_rewraps() {
        let mut terminal = terminal("0123456789abcdefghij");
        assert!(terminal.resize(Size { columns: 10, rows: 4 }));
        assert!(!terminal.resize(Size { columns: 10, rows: 4 }));
        let rows: Vec<String> =
            terminal.screen(true).rows.iter().map(|row| row.iter().map(|cell| cell.text.as_str()).collect()).collect();
        // The cursor's line stays where it was; what it pushed up is in the scrollback.
        assert_eq!(rows, ["abcdefghij", "", "", ""]);
        assert_eq!(terminal.lines(5), ["0123456789abcdefghij"]);
    }
}
