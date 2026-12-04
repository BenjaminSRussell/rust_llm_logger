//! Byte-level Server-Sent Events framing shared by the OpenAI and Anthropic parsers.
//!
//! Events are split on raw byte offsets (never on a lossy UTF-8 copy), so a chunk
//! boundary in the middle of a multi-byte character cannot shift the cut point.
//! Accepts `\n\n`, `\r\n\r\n` and `\r\r` delimiters and `data:` with or without a space.

use bytes::BytesMut;

#[derive(Default)]
pub struct SseFramer {
    buffer: BytesMut,
}

/// Find the first event delimiter; returns (start, delimiter_len).
fn find_delimiter(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        match buf[i] {
            b'\n' if buf.get(i + 1) == Some(&b'\n') => return Some((i, 2)),
            b'\r'
                if buf.get(i + 1) == Some(&b'\n')
                    && buf.get(i + 2) == Some(&b'\r')
                    && buf.get(i + 3) == Some(&b'\n') =>
            {
                return Some((i, 4))
            }
            b'\r' if buf.get(i + 1) == Some(&b'\r') => return Some((i, 2)),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract the joined `data:` payload of one event block.
fn event_data(block: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(block).ok()?;
    let mut data: Vec<&str> = Vec::new();
    for line in text.split(['\n', '\r']) {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data.is_empty() {
        None
    } else {
        Some(data.join("\n"))
    }
}

impl SseFramer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append bytes and return the `data` payloads of every complete event.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        // Only rescan from where the previous scan could have stopped.
        while let Some((pos, len)) = find_delimiter(&self.buffer) {
            let block = self.buffer.split_to(pos + len);
            if let Some(d) = event_data(&block[..pos]) {
                out.push(d);
            }
        }
        out
    }

    /// Flush a trailing event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Vec<String> {
        let rest = self.buffer.split();
        event_data(&rest).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_every_supported_delimiter() {
        let mut f = SseFramer::new();
        let out = f.push(b"data: a\n\ndata: b\r\n\r\ndata: c\r\rdata: d\n\n");
        assert_eq!(out, vec!["a", "b", "c", "d"]);
        assert!(f.finish().is_empty());
    }

    #[test]
    fn data_prefix_with_or_without_space() {
        let mut f = SseFramer::new();
        let out = f.push(b"data:tight\n\ndata: spaced\n\n");
        assert_eq!(out, vec!["tight", "spaced"]);
    }

    #[test]
    fn multi_line_data_is_joined_with_newlines() {
        let mut f = SseFramer::new();
        let out = f.push(b"data: line1\ndata: line2\n\n");
        assert_eq!(out, vec!["line1\nline2"]);
    }

    #[test]
    fn comments_and_other_fields_are_ignored() {
        let mut f = SseFramer::new();
        let out = f.push(b": keep-alive\nevent: message_start\nid: 7\ndata: payload\n\n");
        assert_eq!(out, vec!["payload"]);
    }

    #[test]
    fn event_without_data_produces_nothing() {
        let mut f = SseFramer::new();
        assert!(f.push(b"event: ping\n\n").is_empty());
    }

    #[test]
    fn incomplete_event_waits_for_more_bytes() {
        let mut f = SseFramer::new();
        assert!(f.push(b"data: hel").is_empty());
        assert!(f.push(b"lo\n").is_empty());
        assert_eq!(f.push(b"\n"), vec!["hello"]);
    }

    #[test]
    fn crlf_delimiter_split_across_chunks() {
        let mut f = SseFramer::new();
        assert!(f.push(b"data: x\r\n").is_empty());
        assert_eq!(f.push(b"\r\n"), vec!["x"]);
    }

    #[test]
    fn multibyte_utf8_split_across_chunks_is_preserved() {
        // "é" is two bytes (0xC3 0xA9); split between them.
        let full = "data: café\n\n".as_bytes();
        let cut = full.iter().position(|b| *b == 0xC3).unwrap() + 1;
        let mut f = SseFramer::new();
        assert!(f.push(&full[..cut]).is_empty());
        assert_eq!(f.push(&full[cut..]), vec!["café"]);
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut f = SseFramer::new();
        assert!(f.push(b"data: tail").is_empty());
        assert_eq!(f.finish(), vec!["tail"]);
        assert!(f.finish().is_empty());
    }
}
