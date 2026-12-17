//! ANSI/VT escape sequence & UTF-8 key decoder for the interactive TTY REPL.

use super::editor::KeyEvent;

#[derive(Debug, Default)]
pub(super) struct AnsiKeyDecoder {
    pub(super) buf: Vec<u8>,
    pub(super) queued: Vec<KeyEvent>,
}

impl AnsiKeyDecoder {
    pub(super) fn pop_queued(&mut self) -> Option<KeyEvent> {
        if self.queued.is_empty() {
            None
        } else {
            Some(self.queued.remove(0))
        }
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<KeyEvent> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if self.buf.is_empty() {
                break;
            }
            let b0 = self.buf[0];
            if b0 == 0x1b {
                if self.buf.len() == 1 {
                    break;
                }
                let b1 = self.buf[1];
                if b1 == b'[' {
                    if let Some((ev, consumed)) = parse_csi(&self.buf) {
                        self.buf.drain(..consumed);
                        if let Some(k) = ev {
                            out.push(k);
                        }
                        continue;
                    }
                    break;
                } else if b1 == b'O' {
                    if self.buf.len() < 3 {
                        break;
                    }
                    let k = match self.buf[2] {
                        b'A' => Some(KeyEvent::Up),
                        b'B' => Some(KeyEvent::Down),
                        b'C' => Some(KeyEvent::Right),
                        b'D' => Some(KeyEvent::Left),
                        b'H' => Some(KeyEvent::Home),
                        b'F' => Some(KeyEvent::End),
                        _ => None,
                    };
                    self.buf.drain(..3);
                    if let Some(ev) = k {
                        out.push(ev);
                    }
                    continue;
                } else if b1.is_ascii_alphabetic() || b1.is_ascii_graphic() {
                    self.buf.drain(..2);
                    out.push(KeyEvent::Alt(b1 as char));
                    continue;
                } else {
                    self.buf.drain(..1);
                    out.push(KeyEvent::Esc);
                    continue;
                }
            }

            if b0 < 0x80 {
                self.buf.drain(..1);
                match b0 {
                    b'\r' | b'\n' => out.push(KeyEvent::Enter),
                    0x7f | 0x08 => out.push(KeyEvent::Backspace),
                    0x01..=0x1a => {
                        let ch = (b'a' + (b0 - 1)) as char;
                        out.push(KeyEvent::Ctrl(ch));
                    }
                    0x20..=0x7e => out.push(KeyEvent::Char(b0 as char)),
                    _ => {}
                }
                continue;
            }

            let width = utf8_width(b0);
            if self.buf.len() < width {
                break;
            }
            if let Ok(s) = std::str::from_utf8(&self.buf[..width]) {
                if let Some(ch) = s.chars().next() {
                    out.push(KeyEvent::Char(ch));
                }
                self.buf.drain(..width);
            } else {
                self.buf.drain(..1);
            }
        }
        out
    }

    pub(super) fn flush_pending_esc(&mut self) -> Option<KeyEvent> {
        if self.buf.as_slice() == [0x1b] {
            self.buf.clear();
            Some(KeyEvent::Esc)
        } else {
            None
        }
    }
}

fn utf8_width(first: u8) -> usize {
    if first & 0b1110_0000 == 0b1100_0000 {
        2
    } else if first & 0b1111_0000 == 0b1110_0000 {
        3
    } else if first & 0b1111_1000 == 0b1111_0000 {
        4
    } else {
        1
    }
}

fn parse_csi(buf: &[u8]) -> Option<(Option<KeyEvent>, usize)> {
    for (i, &b) in buf.iter().enumerate().skip(2) {
        if (0x40..=0x7e).contains(&b) {
            let params = &buf[2..i];
            let ev = match b {
                b'A' => Some(KeyEvent::Up),
                b'B' => Some(KeyEvent::Down),
                b'C' => Some(KeyEvent::Right),
                b'D' => Some(KeyEvent::Left),
                b'H' => Some(KeyEvent::Home),
                b'F' => Some(KeyEvent::End),
                b'~' => match params {
                    b"1" | b"7" => Some(KeyEvent::Home),
                    b"3" => Some(KeyEvent::Delete),
                    b"4" | b"8" => Some(KeyEvent::End),
                    _ => None,
                },
                _ => None,
            };
            return Some((ev, i + 1));
        }
        if i > 16 {
            return Some((None, i + 1));
        }
    }
    None
}
