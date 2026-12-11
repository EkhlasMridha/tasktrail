//! Answers to terminal queries. The daemon is the terminal emulator for its sessions, so
//! it must reply when a program asks where the cursor is; ConPTY does so at startup and
//! shows nothing until it gets an answer.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    /// `ESC[6n`: cursor position report.
    CursorPosition,
    /// `ESC[5n`: device status.
    Status,
    /// `ESC[c` / `ESC[0c`: primary device attributes.
    DeviceAttributes,
}

/// Splits output at each query: returns (end of the bytes before and including the query,
/// the query). Bytes after the last query need no reply.
pub fn find(bytes: &[u8]) -> Vec<(usize, Query)> {
    let mut found = Vec::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            let rest = &bytes[i + 2..];
            let hit = if rest.starts_with(b"6n") {
                Some((Query::CursorPosition, 2))
            } else if rest.starts_with(b"5n") {
                Some((Query::Status, 2))
            } else if rest.starts_with(b"0c") {
                Some((Query::DeviceAttributes, 2))
            } else if rest.starts_with(b"c") {
                Some((Query::DeviceAttributes, 1))
            } else {
                None
            };
            if let Some((q, len)) = hit {
                let end = i + 2 + len;
                found.push((end, q));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    found
}

pub fn reply(query: Query, screen: &vt100::Screen) -> String {
    match query {
        Query::CursorPosition => {
            let (row, col) = screen.cursor_position();
            format!("\x1b[{};{}R", row + 1, col + 1)
        }
        Query::Status => "\x1b[0n".to_string(),
        // "VT100 with advanced video", what most terminals answer.
        Query::DeviceAttributes => "\x1b[?1;2c".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_queries() {
        assert_eq!(find(b"\x1b[6n"), vec![(4, Query::CursorPosition)]);
        assert_eq!(find(b"ab\x1b[5nx\x1b[c"), vec![(6, Query::Status), (10, Query::DeviceAttributes)]);
        assert!(find(b"\x1b[31mred\x1b[0m").is_empty());
    }

    #[test]
    fn cursor_report_is_one_based() {
        let mut p = vt100::Parser::new(5, 20, 0);
        p.process(b"\r\nab");
        assert_eq!(reply(Query::CursorPosition, p.screen()), "\x1b[2;3R");
    }
}
