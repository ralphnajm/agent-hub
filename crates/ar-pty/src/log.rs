//! Reading a process's log file (its raw PTY output, appended as it comes)
//! as plain text: the last lines, or what came since a cursor, which is a
//! byte offset in the file.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use crate::screen;

/// How much of the end of a log is read for its last lines.
const TAIL_BYTES: u64 = 1024 * 1024;
/// The most a read since a cursor returns at once; the cursor it gives
/// goes on from there.
const SINCE_BYTES: u64 = 256 * 1024;

/// Some of a log, as plain lines, and the cursor to read on from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub lines: Vec<String>,
    /// Where the next read goes on from: the bytes read so far.
    pub cursor: u64,
    /// Whether there's more after `cursor` already.
    pub more: bool,
}

/// The last `count` lines of the log at `path` (none for a log not written yet).
pub fn tail(path: &Path, count: usize) -> std::io::Result<Read> {
    let Some((mut file, size)) = open(path)? else {
        return Ok(Read { lines: Vec::new(), cursor: 0, more: false });
    };
    let start = size.saturating_sub(TAIL_BYTES);
    let bytes = read_range(&mut file, start, size)?;
    let mut lines = screen::plain(&bytes);
    // Read from the middle of the file, the first line may be cut short.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(count);
    Ok(Read { lines: lines.split_off(skip), cursor: size, more: false })
}

/// The last lines the log at `path` gained since `from`, at most `most` of them and `bytes` bytes
/// in all, and whether there were more before them.
pub fn tail_since(path: &Path, from: u64, most: usize, bytes: usize) -> std::io::Result<(Vec<String>, bool)> {
    let Some((mut file, size)) = open(path)? else { return Ok((Vec::new(), false)) };
    let from = from.min(size);
    let start = from.max(size.saturating_sub(TAIL_BYTES));
    let mut lines = screen::plain(&read_range(&mut file, start, size)?);
    let mut cut = start > from;
    // Read from the middle of the file, the first line may be cut short.
    if cut && lines.len() > 1 {
        lines.remove(0);
    }
    let mut room = bytes;
    let kept = lines.iter().rev().take(most).take_while(|line| {
        let fits = line.len() < room;
        room = room.saturating_sub(line.len() + 1);
        fits
    });
    let skip = lines.len() - kept.count();
    cut |= skip > 0;
    Ok((lines.split_off(skip), cut))
}

/// The size of the log at `path`, but for a character at its end that isn't all there yet.
pub fn whole_size(path: &Path) -> u64 {
    let size = size(path);
    let Ok((end, size)) = bytes_from(path, size.saturating_sub(3), 3) else { return size };
    // The last byte that starts a character, and how long that one is.
    let Some(at) = end.iter().rposition(|byte| byte & 0xC0 != 0x80) else { return size };
    let long = match end[at] {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    };
    let there = end.len() - at;
    if there < long { size - u64::try_from(there).unwrap_or(0) } else { size }
}

/// What the log at `path` gained since `cursor`, up to a bound.
pub fn since(path: &Path, cursor: u64) -> std::io::Result<Read> {
    let Some((mut file, size)) = open(path)? else {
        return Ok(Read { lines: Vec::new(), cursor: 0, more: false });
    };
    // A cursor past the end is of an earlier file: read it all again.
    let start = if cursor > size { 0 } else { cursor };
    let end = size.min(start + SINCE_BYTES);
    let bytes = read_range(&mut file, start, end)?;
    Ok(Read { lines: screen::plain(&bytes), cursor: end, more: end < size })
}

/// The bytes of the log at `path` from `start`, up to `limit` of them, and
/// where they end; for a view following the log as it grows.
pub fn bytes_from(path: &Path, start: u64, limit: u64) -> std::io::Result<(Vec<u8>, u64)> {
    let Some((mut file, size)) = open(path)? else { return Ok((Vec::new(), 0)) };
    let start = if start > size { 0 } else { start };
    let end = size.min(start.saturating_add(limit));
    Ok((read_range(&mut file, start, end)?, end))
}

/// What a command wrote without a terminal (`bytes`), as one shows it: each new line starts at the
/// first column.
pub fn for_terminal(bytes: &[u8]) -> Vec<u8> {
    let mut shown = Vec::with_capacity(bytes.len() + bytes.len() / 16);
    for part in bytes.split_inclusive(|byte| *byte == b'\n') {
        match part {
            [line @ .., b'\n'] => {
                shown.extend_from_slice(line);
                shown.extend_from_slice(b"\r\n");
            }
            rest => shown.extend_from_slice(rest),
        }
    }
    shown
}

/// The size of the log at `path`, 0 before it's written.
pub fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

fn open(path: &Path) -> std::io::Result<Option<(File, u64)>> {
    match File::open(path) {
        Ok(file) => {
            let size = file.metadata()?.len();
            Ok(Some((file, size)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn read_range(file: &mut File, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(usize::try_from(end - start).unwrap_or_default());
    file.take(end - start).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_lines_and_what_came_since() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p1.log");
        assert_eq!(tail(&path, 5).unwrap().lines, Vec::<String>::new());
        std::fs::write(&path, "one\r\n\x1b[32mtwo\x1b[0m\r\nthree\r\n").unwrap();
        let read = tail(&path, 2).unwrap();
        assert_eq!(read.lines, ["two", "three"]);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"four\r\n").unwrap();
        let next = since(&path, read.cursor).unwrap();
        assert_eq!((next.lines, next.more), (vec!["four".to_owned()], false));
        assert_eq!(since(&path, next.cursor).unwrap().lines, Vec::<String>::new());
    }

    #[test]
    fn the_last_of_what_came_since_keeps_to_its_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p1.log");
        std::fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();
        let read = |from, most, bytes| tail_since(&path, from, most, bytes).unwrap();
        assert_eq!(read(4, 10, 100), (vec!["two".into(), "three".into(), "four".into()], false));
        assert_eq!(read(4, 2, 100), (vec!["three".into(), "four".into()], true));
        assert_eq!(read(0, 10, 12), (vec!["three".into(), "four".into()], true));
        assert_eq!(read(19, 10, 100), (Vec::new(), false));
        assert_eq!(tail_since(&dir.path().join("none"), 0, 1, 1).unwrap(), (Vec::new(), false));
    }

    #[test]
    fn a_new_line_starts_at_the_first_column() {
        assert_eq!(for_terminal(b"one\n\ntwo"), b"one\r\n\r\ntwo");
        assert_eq!(for_terminal(b""), b"");
    }

    #[test]
    fn a_character_only_half_written_isnt_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p1.log");
        for (bytes, whole) in
            [(&b"ab"[..], 2), ("aé".as_bytes(), 3), (&"aé".as_bytes()[..2], 1), (&"a😀".as_bytes()[..4], 1)]
        {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(whole_size(&path), whole, "{bytes:?}");
        }
        assert_eq!(whole_size(&dir.path().join("none")), 0);
    }
}
