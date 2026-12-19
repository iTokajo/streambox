//! Read-only Twitch chat over IRC, signed out ("justinfan" nick). One
//! connection; `join` switches channels. Messages are batched and handed to
//! the UI a few times a second, so a busy chat can't flood the UI thread.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub name: String,
    /// "#RRGGBB", or "" for the default.
    pub color: String,
    pub text: String,
}

pub enum Event {
    Messages(Vec<Message>),
    Status(String),
}

enum Cmd {
    Join(String),
    Stop,
}

pub struct Chat {
    tx: Sender<Cmd>,
}

impl Chat {
    pub fn start(on_event: impl Fn(Event) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let _ = std::thread::Builder::new().name("chat".into()).spawn(move || run(rx, on_event));
        Self { tx }
    }

    /// Switches to `login`'s chat ("" leaves the current one).
    pub fn join(&self, login: &str) {
        let _ = self.tx.send(Cmd::Join(login.to_lowercase()));
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

fn run(rx: Receiver<Cmd>, on_event: impl Fn(Event)) {
    let mut want = String::new();
    'outer: loop {
        // Wait for a channel to join.
        while want.is_empty() {
            match rx.recv() {
                Ok(Cmd::Join(c)) => want = c,
                Ok(Cmd::Stop) | Err(_) => return,
            }
        }
        on_event(Event::Status(format!("Connecting to #{want}…")));
        let stream = match TcpStream::connect(("irc.chat.twitch.tv", 6667)) {
            Ok(s) => s,
            Err(e) => {
                on_event(Event::Status(format!("Chat unavailable: {e}")));
                if wait(&rx, &mut want, 10) {
                    return;
                }
                continue;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let mut writer = match stream.try_clone() {
            Ok(w) => w,
            Err(_) => continue,
        };
        let nick = format!("justinfan{}", crate::api::rand_u32() % 90000 + 10000);
        let _ = write!(writer, "CAP REQ :twitch.tv/tags twitch.tv/commands\r\nPASS SCHMOOPIIE\r\nNICK {nick}\r\nJOIN #{want}\r\n");
        let mut joined = want.clone();
        on_event(Event::Status(String::new()));
        let mut reader = BufReader::new(stream);
        let mut batch = Vec::new();
        let mut last_flush = Instant::now();
        let mut line = String::new();
        loop {
            match rx.try_recv() {
                Ok(Cmd::Join(c)) => {
                    if c != joined {
                        if !joined.is_empty() {
                            let _ = write!(writer, "PART #{joined}\r\n");
                        }
                        if !c.is_empty() {
                            let _ = write!(writer, "JOIN #{c}\r\n");
                        }
                        joined = c.clone();
                        want = c;
                        batch.clear();
                        if want.is_empty() {
                            continue 'outer;
                        }
                    }
                }
                Ok(Cmd::Stop) | Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break, // closed: reconnect
                Ok(_) => {
                    let l = line.trim_end();
                    if let Some(rest) = l.strip_prefix("PING") {
                        let _ = write!(writer, "PONG{rest}\r\n");
                    } else if let Some(m) = parse_privmsg(l) {
                        batch.push(m);
                    }
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
            if !batch.is_empty() && last_flush.elapsed() > Duration::from_millis(200) {
                on_event(Event::Messages(std::mem::take(&mut batch)));
                last_flush = Instant::now();
            }
        }
        on_event(Event::Status("Chat disconnected, reconnecting…".into()));
        if wait(&rx, &mut want, 3) {
            return;
        }
    }
}

/// Sleeps `secs`, following Join commands. Returns true on Stop.
fn wait(rx: &Receiver<Cmd>, want: &mut String, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Cmd::Join(c)) => *want = c,
            Ok(Cmd::Stop) => return true,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return true,
            Err(_) => {}
        }
    }
    false
}

/// `@tags :user!user@user.tmi.twitch.tv PRIVMSG #chan :text`
pub fn parse_privmsg(line: &str) -> Option<Message> {
    let (tags, rest) = match line.strip_prefix('@') {
        Some(r) => r.split_once(' ')?,
        None => ("", line),
    };
    let rest = rest.strip_prefix(':')?;
    let (prefix, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("PRIVMSG ")?;
    let (_chan, text) = rest.split_once(" :")?;
    let mut name = String::new();
    let mut color = String::new();
    for kv in tags.split(';') {
        if let Some((k, v)) = kv.split_once('=') {
            match k {
                "display-name" => name = unescape_tag(v),
                "color" => color = v.to_string(),
                _ => {}
            }
        }
    }
    if name.is_empty() {
        name = prefix.split('!').next().unwrap_or("").to_string();
    }
    // "/me" actions arrive as CTCP ACTION.
    let text = text.strip_prefix("\u{1}ACTION ").map(|t| t.trim_end_matches('\u{1}')).unwrap_or(text);
    Some(Message { name, color, text: text.to_string() })
}

fn unescape_tag(v: &str) -> String {
    v.replace("\\s", " ").replace("\\:", ";").replace("\\\\", "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_messages() {
        let l = "@badge-info=;badges=premium/1;color=#FF7E00;display-name=Some\\sOne;emotes=;id=x;mod=0 :someone!someone@someone.tmi.twitch.tv PRIVMSG #chan :hello there";
        let m = parse_privmsg(l).unwrap();
        assert_eq!(m, Message { name: "Some One".into(), color: "#FF7E00".into(), text: "hello there".into() });
        let l = ":bob!bob@bob.tmi.twitch.tv PRIVMSG #chan :\u{1}ACTION waves\u{1}";
        assert_eq!(parse_privmsg(l).unwrap().text, "waves");
        assert!(parse_privmsg(":tmi.twitch.tv 001 justinfan1 :Welcome, GLHF!").is_none());
    }
}
