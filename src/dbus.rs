//! Just enough D-Bus to hold a logind "delay" inhibitor and hear `PrepareForShutdown`: the
//! EXTERNAL authentication, method calls with string arguments, and reading replies and signals
//! (with the file descriptor `Inhibit` returns).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

const PATH: u8 = 1;
const INTERFACE: u8 = 2;
const MEMBER: u8 = 3;
const ERROR_NAME: u8 = 4;
const REPLY_SERIAL: u8 = 5;
const DESTINATION: u8 = 6;
const SIGNATURE: u8 = 8;
const UNIX_FDS: u8 = 9;

/// Messages larger than this are refused (logind's are tiny).
const MAX_MESSAGE: usize = 1 << 20;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

/// Encodes D-Bus values, aligned relative to the start of the buffer.
#[derive(Default)]
struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn align(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }

    fn u32(&mut self, v: u32) {
        self.align(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn string(&mut self, s: &str) {
        self.u32(u32::try_from(s.len()).unwrap_or(u32::MAX));
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }

    fn signature(&mut self, s: &str) {
        self.buf.push(u8::try_from(s.len()).unwrap_or(u8::MAX));
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }

    /// A header field: (code, variant).
    fn field(&mut self, code: u8, sig: &str, value: &str) {
        self.align(8);
        self.buf.push(code);
        self.signature(sig);
        if sig == "g" {
            self.signature(value);
        } else {
            self.string(value);
        }
    }
}

/// A method call with string arguments only.
pub fn method_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    args: &[&str],
) -> Vec<u8> {
    let mut body = Writer::default();
    for a in args {
        body.string(a);
    }
    let mut w = Writer::default();
    w.buf.extend_from_slice(&[b'l', METHOD_CALL, 0, 1]);
    w.u32(u32::try_from(body.buf.len()).unwrap_or(u32::MAX));
    w.u32(serial);
    let len_at = w.buf.len();
    w.u32(0);
    let start = len_at + 4;
    w.field(PATH, "o", path);
    w.field(INTERFACE, "s", iface);
    w.field(MEMBER, "s", member);
    w.field(DESTINATION, "s", dest);
    if !args.is_empty() {
        w.field(SIGNATURE, "g", &"s".repeat(args.len()));
    }
    let fields_len = u32::try_from(w.buf.len() - start).unwrap_or(u32::MAX);
    if let Some(slot) = w.buf.get_mut(len_at..len_at + 4) {
        slot.copy_from_slice(&fields_len.to_le_bytes());
    }
    w.align(8);
    w.buf.extend_from_slice(&body.buf);
    w.buf
}

#[derive(Debug, Default)]
pub struct Message {
    pub kind: u8,
    pub reply_serial: Option<u32>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub signature: String,
    pub body: Vec<u8>,
    pub fds: Vec<OwnedFd>,
    big_endian: bool,
}

/// Reads D-Bus values from a buffer, aligned relative to its start.
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl Reader<'_> {
    fn align(&mut self, n: usize) {
        self.pos = self.pos.next_multiple_of(n);
    }

    fn u8(&mut self) -> io::Result<u8> {
        let v = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| invalid("short message"))?;
        self.pos += 1;
        Ok(v)
    }

    fn u32(&mut self) -> io::Result<u32> {
        self.align(4);
        let b: [u8; 4] = self
            .buf
            .get(self.pos..self.pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| invalid("short message"))?;
        self.pos += 4;
        Ok(if self.big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    fn bytes(&mut self, n: usize) -> io::Result<String> {
        let s = self
            .buf
            .get(self.pos..self.pos + n)
            .ok_or_else(|| invalid("short message"))?;
        self.pos += n + 1; // and the NUL
        Ok(String::from_utf8_lossy(s).into_owned())
    }

    fn string(&mut self) -> io::Result<String> {
        let n = self.u32()? as usize;
        self.bytes(n)
    }

    fn signature(&mut self) -> io::Result<String> {
        let n = usize::from(self.u8()?);
        self.bytes(n)
    }
}

impl Message {
    /// The first argument of a body that starts with a `u32`-sized value (`b`, `h`, `u`).
    pub fn first_u32(&self) -> Option<u32> {
        Reader {
            buf: &self.body,
            pos: 0,
            big_endian: self.big_endian,
        }
        .u32()
        .ok()
    }

    /// The first argument of a body that starts with a string.
    pub fn first_string(&self) -> Option<String> {
        Reader {
            buf: &self.body,
            pos: 0,
            big_endian: self.big_endian,
        }
        .string()
        .ok()
    }
}

/// Splits one complete message off the front of `buf`, if there is one. Returns the message and
/// how many file descriptors it carries.
fn parse(buf: &[u8]) -> io::Result<Option<(Message, usize, usize)>> {
    if buf.len() < 16 {
        return Ok(None);
    }
    let big_endian = match buf.first() {
        Some(b'l') => false,
        Some(b'B') => true,
        _ => return Err(invalid("bad endianness")),
    };
    let mut r = Reader {
        buf,
        pos: 4,
        big_endian,
    };
    let body_len = r.u32()? as usize;
    let _serial = r.u32()?;
    let fields_len = r.u32()? as usize;
    let header_len = (16 + fields_len).next_multiple_of(8);
    let total = header_len + body_len;
    if total > MAX_MESSAGE {
        return Err(invalid("message too large"));
    }
    if buf.len() < total {
        return Ok(None);
    }
    let mut m = Message {
        kind: *buf.get(1).ok_or_else(|| invalid("short message"))?,
        big_endian,
        ..Message::default()
    };
    let mut nfds = 0;
    let end = 16 + fields_len;
    while r.pos < end {
        r.align(8);
        if r.pos >= end {
            break;
        }
        let code = r.u8()?;
        let sig = r.signature()?;
        match sig.as_str() {
            "s" | "o" => {
                let v = r.string()?;
                match code {
                    PATH => m.path = Some(v),
                    INTERFACE => m.interface = Some(v),
                    MEMBER => m.member = Some(v),
                    ERROR_NAME => m.error_name = Some(v),
                    _ => {}
                }
            }
            "g" => {
                let v = r.signature()?;
                if code == SIGNATURE {
                    m.signature = v;
                }
            }
            "u" => {
                let v = r.u32()?;
                match code {
                    REPLY_SERIAL => m.reply_serial = Some(v),
                    UNIX_FDS => nfds = v as usize,
                    _ => {}
                }
            }
            _ => return Err(invalid("unexpected header field type")),
        }
    }
    m.body = buf
        .get(header_len..total)
        .ok_or_else(|| invalid("short message"))?
        .to_vec();
    Ok(Some((m, total, nfds)))
}

pub struct Bus {
    sock: UnixStream,
    buf: Vec<u8>,
    fds: VecDeque<OwnedFd>,
    queued: VecDeque<Message>,
    serial: u32,
}

/// The system bus's socket path, from `$DBUS_SYSTEM_BUS_ADDRESS` (`unix:path=…`) or the default.
fn system_bus_path() -> String {
    std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
        .ok()
        .and_then(|a| {
            a.split(';').find_map(|addr| {
                let rest = addr.strip_prefix("unix:")?;
                rest.split(',')
                    .find_map(|kv| kv.strip_prefix("path="))
                    .map(str::to_owned)
            })
        })
        .unwrap_or_else(|| "/run/dbus/system_bus_socket".to_owned())
}

impl Bus {
    pub fn system() -> io::Result<Self> {
        let mut sock = UnixStream::connect(system_bus_path())?;
        let uid = rustix::process::getuid().as_raw().to_string();
        let hex: String = uid.bytes().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        sock.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        let ok = read_line(&mut sock)?;
        if !ok.starts_with("OK ") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("D-Bus authentication refused: {ok}"),
            ));
        }
        sock.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
        let agree = read_line(&mut sock)?;
        if !agree.starts_with("AGREE_UNIX_FD") {
            return Err(invalid("the bus doesn't pass file descriptors"));
        }
        sock.write_all(b"BEGIN\r\n")?;
        let mut bus = Self {
            sock,
            buf: Vec::new(),
            fds: VecDeque::new(),
            queued: VecDeque::new(),
            serial: 0,
        };
        bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            &[],
        )?;
        Ok(bus)
    }

    /// Calls a method and waits for its answer. Signals that arrive meanwhile are kept for
    /// `next()`.
    pub fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: &[&str],
    ) -> io::Result<Message> {
        self.serial += 1;
        let serial = self.serial;
        self.sock
            .write_all(&method_call(serial, dest, path, iface, member, args))?;
        loop {
            let m = self.read()?;
            if m.reply_serial == Some(serial) && matches!(m.kind, METHOD_RETURN | ERROR) {
                if m.kind == ERROR {
                    let name = m.error_name.clone().unwrap_or_default();
                    let text = m.first_string().unwrap_or_default();
                    return Err(io::Error::other(format!("{member}: {name}: {text}")));
                }
                return Ok(m);
            }
            if m.kind == SIGNAL {
                self.queued.push_back(m);
            }
        }
    }

    /// The next signal.
    pub fn next_signal(&mut self) -> io::Result<Message> {
        if let Some(m) = self.queued.pop_front() {
            return Ok(m);
        }
        loop {
            let m = self.read()?;
            if m.kind == SIGNAL {
                return Ok(m);
            }
        }
    }

    fn read(&mut self) -> io::Result<Message> {
        loop {
            if let Some((mut m, used, nfds)) = parse(&self.buf)? {
                self.buf.drain(..used);
                for _ in 0..nfds {
                    if let Some(fd) = self.fds.pop_front() {
                        m.fds.push(fd);
                    }
                }
                return Ok(m);
            }
            let mut data = [0u8; 4096];
            let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
            let mut cmsg = RecvAncillaryBuffer::new(&mut space);
            let got = recvmsg(
                &self.sock,
                &mut [io::IoSliceMut::new(&mut data)],
                &mut cmsg,
                RecvFlags::CMSG_CLOEXEC,
            )?;
            for msg in cmsg.drain() {
                if let RecvAncillaryMessage::ScmRights(fds) = msg {
                    self.fds.extend(fds);
                }
            }
            if got.bytes == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the bus closed the connection",
                ));
            }
            self.buf
                .extend_from_slice(data.get(..got.bytes).unwrap_or_default());
        }
    }
}

fn read_line(sock: &mut UnixStream) -> io::Result<String> {
    let mut line = Vec::new();
    let mut b = [0u8];
    while !line.ends_with(b"\r\n") {
        if sock.read(&mut b)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the bus closed the connection",
            ));
        }
        line.push(b[0]);
        if line.len() > 4096 {
            return Err(invalid("line too long"));
        }
    }
    line.truncate(line.len() - 2);
    Ok(String::from_utf8_lossy(&line).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_parses_a_call() {
        let msg = method_call(
            7,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "Inhibit",
            &["shutdown", "tmux-revive", "why", "delay"],
        );
        let (m, used, nfds) = parse(&msg).unwrap().unwrap();
        assert_eq!(used, msg.len());
        assert_eq!(nfds, 0);
        assert_eq!(m.kind, METHOD_CALL);
        assert_eq!(m.member.as_deref(), Some("Inhibit"));
        assert_eq!(m.path.as_deref(), Some("/org/freedesktop/login1"));
        assert_eq!(m.signature, "ssss");
        assert_eq!(m.first_string().as_deref(), Some("shutdown"));
        // An incomplete message waits for more bytes.
        assert!(parse(&msg[..msg.len() - 1]).unwrap().is_none());
    }
}
