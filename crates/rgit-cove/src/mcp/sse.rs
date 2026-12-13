//! A parser of server-sent events (the `text/event-stream` format of the HTML standard), as far as the
//! MCP bridge needs it: `data` lines joined into one event, `id`, comments ignored, events dispatched at
//! a blank line. `event` names and `retry` times are ignored: MCP sends every message as the default
//! event, and the bridge reopens a stream after a fixed pause.

/// One dispatched event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    /// The data lines, joined with `\n`.
    pub data: String,
    /// The event id, when the event set one.
    pub id: Option<String>,
}

/// Why a stream cannot be parsed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooLarge;

/// Turns the chunks of an event stream into events.
#[derive(Debug)]
pub(crate) struct Parser {
    line: Vec<u8>,
    after_cr: bool,
    data: String,
    has_data: bool,
    id: Option<String>,
    max_event_bytes: usize,
}

impl Parser {
    /// A parser that refuses events (and lines) longer than `max_event_bytes`.
    pub(crate) fn new(max_event_bytes: usize) -> Parser {
        Parser {
            line: Vec::new(),
            after_cr: false,
            data: String::new(),
            has_data: false,
            id: None,
            max_event_bytes,
        }
    }

    /// Feeds the next bytes; returns the events they complete.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<Event>, TooLarge> {
        let mut events = Vec::new();
        for &byte in chunk {
            match byte {
                b'\n' if self.after_cr => self.after_cr = false,
                b'\n' | b'\r' => {
                    self.after_cr = byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    if let Some(event) = self.line_done(&line)? {
                        events.push(event);
                    }
                }
                _ => {
                    self.after_cr = false;
                    if self.line.len() >= self.max_event_bytes {
                        return Err(TooLarge);
                    }
                    self.line.push(byte);
                }
            }
        }
        Ok(events)
    }

    fn line_done(&mut self, line: &[u8]) -> Result<Option<Event>, TooLarge> {
        if line.is_empty() {
            if !self.has_data {
                return Ok(None);
            }
            self.has_data = false;
            return Ok(Some(Event {
                data: std::mem::take(&mut self.data),
                id: self.id.clone(),
            }));
        }
        if line[0] == b':' {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(line);
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_ref(), ""),
        };
        match field {
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                if self.data.len() + value.len() > self.max_event_bytes {
                    return Err(TooLarge);
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            // `event` names and `retry` times do not matter to the bridge.
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(parser: &mut Parser, chunks: &[&[u8]]) -> Vec<Event> {
        chunks
            .iter()
            .flat_map(|chunk| parser.push(chunk).unwrap())
            .collect()
    }

    #[test]
    fn events_are_dispatched_at_blank_lines_across_chunks() {
        let mut parser = Parser::new(1024);
        let events = all(
            &mut parser,
            &[
                b"id: 0\nretry: 3000\ndata:\n\n: keep-alive\n\nda",
                b"ta: {\"a\":1}\r",
                b"\n\r\nid: 7\ndata: x\ndata:y\r\rdata: z",
            ],
        );
        assert_eq!(
            events,
            [
                Event {
                    data: String::new(),
                    id: Some("0".into())
                },
                Event {
                    data: "{\"a\":1}".into(),
                    id: Some("0".into())
                },
                Event {
                    data: "x\ny".into(),
                    id: Some("7".into())
                },
            ]
        );
        // "data: z" waits for its blank line.
        assert_eq!(parser.push(b"\n\n").unwrap()[0].data, "z");
    }

    #[test]
    fn oversized_events_are_refused() {
        let mut parser = Parser::new(8);
        assert_eq!(parser.push(b"data: 0123456789\n"), Err(TooLarge));
        let mut parser = Parser::new(10);
        assert_eq!(
            parser.push(b"data:01234\ndata:56789\n"),
            Err(TooLarge),
            "the joined data counts"
        );
    }
}
