//! Downloads files and unpacks archives, for emulators (#89).
//!
//! A download goes to `<name>.part` and gets its real name once it's
//! complete and checked. If it's cancelled or the connection drops, the
//! `.part` file stays and the next try continues from it, as long as the
//! server still has the same file: libretro replaces its cores every night,
//! and half of each would be a broken one. The server's ETag, kept in
//! `<name>.etag`, tells.
//!
//! Nothing here tries again by itself. The functions block, so call them
//! from a background thread. Like `library`, no GPUI dependency, so it's
//! unit tested with `cargo test`.

use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};
use ureq::http::{header, StatusCode};

/// Give up when nothing arrives for this long.
const STALLED: Duration = Duration::from_secs(30);

/// More than any list of files needs.
const MOST_TEXT: usize = 1024 * 1024;

/// How soon a cancel is noticed.
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum Error {
    /// The server couldn't be reached.
    Offline,
    /// The connection dropped part-way. Trying again continues from there.
    Interrupted,
    Cancelled,
    /// The server doesn't have this file.
    NotFound,
    NoSpace,
    /// What arrived isn't the file that was expected.
    Damaged,
    /// Another ROM Manager is downloading the same file.
    Busy,
    /// Anything else, in words.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Error::Offline => "Couldn't reach the server. Check the internet connection.",
            Error::Interrupted => "The connection was lost. Try again to continue the download.",
            Error::Cancelled => "The download was cancelled.",
            Error::NotFound => "The server doesn't have this file.",
            Error::NoSpace => "There isn't enough disk space.",
            Error::Damaged => "The downloaded file is damaged.",
            Error::Busy => "This file is already being downloaded.",
            Error::Other(text) => text,
        })
    }
}

impl std::error::Error for Error {}

/// A problem with a file on this computer.
impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Error::NoSpace,
            _ => Error::Other(err.to_string()),
        }
    }
}

/// What a file's contents must add up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksum {
    Sha256([u8; 32]),
    Crc32(u32),
}

impl Checksum {
    /// `Error::Damaged` if `file` has other contents.
    pub fn check(self, file: &Path) -> Result<(), Error> {
        let mut file = File::open(file)?;
        let matches = match self {
            Checksum::Sha256(expected) => {
                let mut hash = Sha256::new();
                io::copy(&mut file, &mut hash)?;
                hash.finalize()[..] == expected
            }
            Checksum::Crc32(expected) => {
                let mut hash = crc32fast::Hasher::new();
                let mut buf = vec![0; 64 * 1024];
                loop {
                    match file.read(&mut buf)? {
                        0 => break,
                        n => hash.update(&buf[..n]),
                    }
                }
                hash.finalize() == expected
            }
        };
        if matches { Ok(()) } else { Err(Error::Damaged) }
    }
}

/// The bytes of a SHA-256 in hexadecimal. Only for ones in the code, which
/// tests check.
pub fn sha256(hex: &str) -> [u8; 32] {
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("a SHA-256"))
}

/// Bytes so far, and the total if the server said.
pub type OnProgress<'a> = &'a dyn Fn(u64, Option<u64>);

pub struct Client {
    agent: ureq::Agent,
    stalled: Duration,
}

type Request = ureq::RequestBuilder<ureq::typestate::WithoutBody>;

/// What the network thread hands over: first the answer, then its body.
enum Event {
    Answer(Answer),
    Data(Vec<u8>),
    End,
    Failed(Error),
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    /// Size of the body, which is only the rest of the file on a 206.
    length: Option<u64>,
    /// Where a 206 starts.
    start: Option<u64>,
}

impl Client {
    /// For everything but tests, which use a local server without `https`.
    pub fn https() -> Self {
        Self::new(true, STALLED)
    }

    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self::new(false, Duration::from_millis(500))
    }

    fn new(https_only: bool, stalled: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(https_only)
            .http_status_as_error(false)
            .timeout_resolve(Some(stalled))
            .timeout_connect(Some(stalled))
            .timeout_recv_response(Some(stalled))
            // Covers the whole body. Only there to end a thread whose
            // connection stalled: `fetch` stops waiting for it long before.
            .timeout_recv_body(Some(Duration::from_secs(12 * 60 * 60)))
            .user_agent(concat!("retropie-rom-manager/", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent: config.into(), stalled }
    }

    /// The text at `url`, for something small like a list of files.
    pub fn text(&self, url: &str, cancel: &AtomicBool) -> Result<String, Error> {
        let events = self.request(self.agent.get(url));
        found(self.answer(&events, cancel)?.status)?;
        let mut text = Vec::new();
        loop {
            match self.next(&events, cancel)? {
                Event::Data(data) if text.len() + data.len() > MOST_TEXT => return Err(Error::Damaged),
                Event::Data(data) => text.extend(data),
                Event::End => return Ok(String::from_utf8_lossy(&text).into_owned()),
                Event::Failed(err) => return Err(err),
                Event::Answer(_) => unreachable!("sent once, before the body"),
            }
        }
    }

    /// The size of the file at `url`, if the server says.
    pub fn size(&self, url: &str, cancel: &AtomicBool) -> Result<Option<u64>, Error> {
        let answer = self.answer(&self.request(self.agent.head(url)), cancel)?;
        found(answer.status)?;
        Ok(answer.length)
    }

    /// Download `url` into the folder `dir` and return the file. Setting
    /// `cancel` stops it.
    pub fn fetch(
        &self,
        url: &str,
        dir: &Path,
        checksum: Option<Checksum>,
        cancel: &AtomicBool,
        on_progress: OnProgress,
    ) -> Result<PathBuf, Error> {
        let name = url.rsplit('/').next().filter(|n| !n.is_empty() && !n.starts_with('.') && !n.contains(['?', '#']));
        let name = name.ok_or_else(|| Error::Other(format!("{url} doesn't name a file")))?;
        fs::create_dir_all(dir)?;
        let (part, etag) = (dir.join(format!("{name}.part")), dir.join(format!("{name}.etag")));
        let mut file = File::options().create(true).truncate(false).read(true).write(true).open(&part)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }

        let result = self
            .receive(url, &mut file, &etag, cancel, on_progress)
            .and_then(|()| checksum.map_or(Ok(()), |c| c.check(&part)))
            .and_then(|()| {
                let done = dir.join(name);
                fs::rename(&part, &done)?;
                Ok(done)
            });
        match &result {
            // Worth continuing later.
            Err(Error::Offline | Error::Interrupted | Error::Cancelled) if file.metadata().is_ok_and(|m| m.len() > 0) => {}
            _ => {
                // After a success only the ETag is left. A full disk needs
                // its space back, and the rest can't be continued.
                let _ = fs::remove_file(&etag);
                if result.is_err() {
                    let _ = fs::remove_file(&part);
                }
            }
        }
        // Closing the file isn't enough: a program being started just now
        // has a copy of it, and with that the lock.
        let _ = file.unlock();
        result
    }

    /// Get the whole of `url` into `file`, continuing what it has if that's
    /// still possible.
    fn receive(
        &self,
        url: &str,
        file: &mut File,
        etag: &Path,
        cancel: &AtomicBool,
        on_progress: OnProgress,
    ) -> Result<(), Error> {
        let have = file.metadata()?.len();
        // A weak ETag (`W/"…"`) doesn't promise the same bytes.
        let saved = fs::read_to_string(etag).ok().filter(|tag| have > 0 && tag.starts_with('"'));
        let mut request = self.agent.get(url);
        if let Some(tag) = saved {
            request = request.header(header::RANGE, format!("bytes={have}-")).header(header::IF_RANGE, tag);
        }
        let mut events = self.request(request);
        let mut answer = self.answer(&events, cancel)?;
        let continues = answer.status == StatusCode::PARTIAL_CONTENT && answer.start == Some(have);
        if !continues && (answer.status == StatusCode::PARTIAL_CONTENT || answer.status == StatusCode::RANGE_NOT_SATISFIABLE) {
            // Not the part that was asked for, so ask for all of it.
            events = self.request(self.agent.get(url));
            answer = self.answer(&events, cancel)?;
        }
        if !continues {
            found(answer.status)?;
        }

        let mut done = if continues { have } else { 0 };
        if !continues {
            // Emptied before its ETag changes, so the two never disagree.
            file.set_len(0)?;
            fs::write(etag, answer.etag.unwrap_or_default())?;
        }
        file.seek(SeekFrom::Start(done))?;
        let total = answer.length.map(|length| done + length);
        on_progress(done, total);
        loop {
            match self.next(&events, cancel)? {
                Event::Data(data) => {
                    file.write_all(&data)?;
                    done += data.len() as u64;
                    on_progress(done, total);
                }
                Event::End if total.is_some_and(|total| done < total) => return Err(Error::Interrupted),
                Event::End => break,
                Event::Failed(err) => return Err(err),
                Event::Answer(_) => unreachable!("sent once, before the body"),
            }
        }
        file.sync_all()?;
        Ok(())
    }

    fn answer(&self, events: &Receiver<Event>, cancel: &AtomicBool) -> Result<Answer, Error> {
        match self.next(events, cancel) {
            Ok(Event::Answer(answer)) => Ok(answer),
            Ok(Event::Failed(err)) => Err(err),
            Err(Error::Interrupted) => Err(Error::Offline),
            Err(err) => Err(err),
            Ok(Event::Data(_) | Event::End) => unreachable!("the answer is sent first"),
        }
    }

    /// Wait for the network thread, but not past a cancel or a stall.
    fn next(&self, events: &Receiver<Event>, cancel: &AtomicBool) -> Result<Event, Error> {
        let waiting = Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match events.recv_timeout(POLL.min(self.stalled)) {
                Ok(event) => return Ok(event),
                Err(RecvTimeoutError::Timeout) if waiting.elapsed() < self.stalled => {}
                Err(_) => return Err(Error::Interrupted),
            }
        }
    }

    /// Send `request` on a thread of its own, because a blocked read can't
    /// be cancelled. The thread ends when the receiver is dropped.
    fn request(&self, request: Request) -> Receiver<Event> {
        let (send, events) = sync_channel(4);
        std::thread::spawn(move || {
            if let Err(err) = transfer(request, &send) {
                let _ = send.send(Event::Failed(err));
            }
        });
        events
    }
}

/// `Ok` if the server sent what was asked for.
fn found(status: StatusCode) -> Result<(), Error> {
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::NOT_FOUND | StatusCode::GONE => Err(Error::NotFound),
        status => Err(Error::Other(format!("The server answered with an error ({status})."))),
    }
}

fn transfer(request: Request, send: &SyncSender<Event>) -> Result<(), Error> {
    let response = request.call().map_err(|err| {
        log::warn!("download failed: {err}");
        match err {
            // How rustls reports a certificate it doesn't accept.
            ureq::Error::Io(err) if err.kind() == ErrorKind::InvalidData => Error::Other(
                "Couldn't make a secure connection to the server. Check this computer's date and time.".into(),
            ),
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Timeout(_) | ureq::Error::Io(_) => Error::Offline,
            other => Error::Other(format!("The download failed: {other}.")),
        }
    })?;
    let text = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
    let answer = Answer {
        status: response.status(),
        etag: text(header::ETAG).map(str::to_string),
        length: text(header::CONTENT_LENGTH).and_then(|v| v.parse().ok()),
        // "bytes 1000-990876/990877"
        start: text(header::CONTENT_RANGE).and_then(|v| v.strip_prefix("bytes ")?.split('-').next()?.parse().ok()),
    };
    if send.send(Event::Answer(answer)).is_err() {
        return Ok(());
    }
    let mut body = response.into_body().into_reader();
    loop {
        let mut data = vec![0; 64 * 1024];
        let n = match body.read(&mut data) {
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                log::warn!("download stopped: {err}");
                return Err(Error::Interrupted);
            }
        };
        data.truncate(n);
        let event = if n == 0 { Event::End } else { Event::Data(data) };
        if send.send(event).is_err() || n == 0 {
            return Ok(());
        }
    }
}

/// Unpack a zip into a new temporary folder inside `beside`, which has to be
/// on the same disk as the final place so `install` can rename it there. The
/// folder is deleted when it's dropped. Refuses a zip with anything that
/// would land outside it.
pub fn unpack(zip: &Path, beside: &Path, cancel: &AtomicBool) -> Result<tempfile::TempDir, Error> {
    fs::create_dir_all(beside)?;
    let dir = tempfile::Builder::new().prefix(".unpack-").tempdir_in(beside)?;
    let mut archive = zip::ZipArchive::new(File::open(zip)?).map_err(zip_error)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(zip_error)?;
        // A link could point anywhere, and later entries would follow it.
        let path = entry.enclosed_name().filter(|_| !entry.is_symlink());
        let Some(path) = path.map(|path| dir.path().join(path)) else {
            log::warn!("{} has an unsafe entry: {}", zip.display(), entry.name());
            return Err(Error::Damaged);
        };
        if entry.is_dir() {
            fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = File::create(&path)?;
        let mut buf = vec![0; 64 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            // Reading also checks the entry against the zip's own CRC-32.
            match entry.read(&mut buf).map_err(|_| Error::Damaged)? {
                0 => break,
                n => file.write_all(&buf[..n])?,
            }
        }
        if let Some(mode) = entry.unix_mode() {
            // Keeps programs runnable. Never setuid, and always ours to change.
            file.set_permissions(fs::Permissions::from_mode(mode & 0o755 | 0o600))?;
        }
        file.sync_all()?;
    }
    Ok(dir)
}

fn zip_error(err: zip::result::ZipError) -> Error {
    match err {
        zip::result::ZipError::Io(err) if err.kind() != ErrorKind::UnexpectedEof => err.into(),
        other => {
            log::warn!("couldn't unpack: {other}");
            Error::Damaged
        }
    }
}

/// Put an unpacked file or folder in its final place, in one step: `to` is
/// always the old one or the new one. A file replaces an existing file. A
/// folder doesn't replace one with something in it, which is an error.
pub fn install(from: &Path, to: &Path) -> Result<(), Error> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(fs::rename(from, to)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use zip::write::SimpleFileOptions;

    /// What the server does with each request.
    #[derive(Clone)]
    struct Serve {
        file: Vec<u8>,
        etag: &'static str,
        /// Stop after this many bytes of the body: hang up, or go silent.
        stop_after: Option<(usize, bool)>,
        /// Answer a range request with the wrong part, or with a 416.
        bad_range: Option<u16>,
    }

    struct Server {
        url: String,
        serve: Arc<Mutex<Serve>>,
        /// The `Range` of each request.
        ranges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl Server {
        fn new(file: &[u8]) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/cores/core.zip", listener.local_addr().unwrap());
            let serve = Arc::new(Mutex::new(Serve { file: file.into(), etag: "\"1\"", stop_after: None, bad_range: None }));
            let ranges = Arc::new(Mutex::new(Vec::new()));
            let (s, r) = (serve.clone(), ranges.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (serve, ranges) = (s.lock().unwrap().clone(), r.clone());
                    std::thread::spawn(move || answer(stream, serve, &ranges));
                }
            });
            Self { url, serve, ranges }
        }

        fn set(&self, change: impl FnOnce(&mut Serve)) {
            change(&mut self.serve.lock().unwrap());
        }

        fn last_range(&self) -> Option<String> {
            self.ranges.lock().unwrap().last().unwrap().clone()
        }

        fn fetch(&self, dir: &Path) -> Result<PathBuf, Error> {
            self.fetch_checked(dir, None)
        }

        fn fetch_checked(&self, dir: &Path, checksum: Option<Checksum>) -> Result<PathBuf, Error> {
            client().fetch(&self.url, dir, checksum, &AtomicBool::new(false), &|_, _| {})
        }
    }

    fn client() -> Client {
        Client::for_tests()
    }

    fn answer(mut stream: std::net::TcpStream, serve: Serve, ranges: &Mutex<Vec<Option<String>>>) {
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
        let Some(first) = lines.next() else { return };
        let headers: Vec<(String, String)> = lines
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.split_once(": ").map(|(k, v)| (k.to_lowercase(), v.to_string())))
            .collect();
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        ranges.lock().unwrap().push(header("range"));
        let start = header("range")
            .filter(|_| header("if-range").as_deref() == Some(serve.etag))
            .and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
        let len = serve.file.len();
        let (head, body) = match (start, serve.bad_range) {
            _ if !first.contains("/core.zip") => ("404 Not Found".to_string(), &b"no"[..]),
            (Some(_), Some(416)) => ("416 Range Not Satisfiable".into(), &b""[..]),
            (Some(_), Some(_)) => (format!("206 Partial Content\r\nContent-Range: bytes 1-{}/{len}", len - 1), &serve.file[1..]),
            (Some(n), None) => (format!("206 Partial Content\r\nContent-Range: bytes {n}-{}/{len}", len - 1), &serve.file[n..]),
            (None, _) => ("200 OK".into(), &serve.file[..]),
        };
        let etag = serve.etag;
        let head = format!("HTTP/1.1 {head}\r\nETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(head.as_bytes());
        let (stop, silent) = serve.stop_after.unwrap_or((usize::MAX, false));
        let _ = stream.write_all(&body[..stop.min(body.len())]);
        if silent {
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    /// Different bytes everywhere, and more than one read.
    fn contents(seed: u32) -> Vec<u8> {
        (0..100_000u32).flat_map(|n| (n.wrapping_mul(2654435761) ^ seed).to_le_bytes()).collect()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn downloads_a_whole_file() {
        let (tmp, data) = (tempfile::tempdir().unwrap(), contents(1));
        let server = Server::new(&data);
        let seen = RefCell::new(Vec::new());
        let dir = tmp.path().join("new/downloads");
        let sha = Checksum::Sha256(Sha256::digest(&data).into());
        let file = client()
            .fetch(&server.url, &dir, Some(sha), &AtomicBool::new(false), &|done, total| seen.borrow_mut().push((done, total)))
            .unwrap();
        assert_eq!(file, dir.join("core.zip"));
        assert!(fs::read(&file).unwrap() == data);
        assert_eq!(names(&dir), ["core.zip"], "nothing else is left");

        let (seen, total) = (seen.into_inner(), data.len() as u64);
        assert_eq!((seen[0], *seen.last().unwrap()), ((0, Some(total)), (total, Some(total))));
        assert!(seen.is_sorted());
    }

    #[test]
    fn continues_after_the_connection_drops() {
        let (tmp, data) = (tempfile::tempdir().unwrap(), contents(1));
        let server = Server::new(&data);
        server.set(|s| s.stop_after = Some((150_000, false)));
        assert!(matches!(server.fetch(tmp.path()), Err(Error::Interrupted)));
        assert_eq!(names(tmp.path()), ["core.zip.etag", "core.zip.part"]);

        server.set(|s| s.stop_after = None);
        let crc = Checksum::Crc32(crc32fast::hash(&data));
        let file = server.fetch_checked(tmp.path(), Some(crc)).unwrap();
        assert_eq!(server.last_range().as_deref(), Some("bytes=150000-"));
        assert!(fs::read(file).unwrap() == data);
        assert_eq!(names(tmp.path()), ["core.zip"]);
    }

    #[test]
    fn starts_over_when_the_file_changed() {
        let (tmp, new) = (tempfile::tempdir().unwrap(), contents(2));
        let server = Server::new(&contents(1));
        server.set(|s| s.stop_after = Some((150_000, false)));
        server.fetch(tmp.path()).unwrap_err();
        server.set(|s| *s = Serve { file: new.clone(), etag: "\"2\"", stop_after: None, bad_range: None });
        assert!(fs::read(server.fetch(tmp.path()).unwrap()).unwrap() == new);
    }

    #[test]
    fn starts_over_when_the_server_cannot_continue() {
        let data = contents(1);
        for bad in [206, 416] {
            let tmp = tempfile::tempdir().unwrap();
            let server = Server::new(&data);
            server.set(|s| s.stop_after = Some((150_000, false)));
            server.fetch(tmp.path()).unwrap_err();
            server.set(|s| (s.stop_after, s.bad_range) = (None, Some(bad)));
            assert!(fs::read(server.fetch(tmp.path()).unwrap()).unwrap() == data, "{bad}");
            assert_eq!(server.ranges.lock().unwrap().len(), 3, "asked once more, not in a loop");
        }
        // Without a strong ETag nothing says the file is the same.
        let tmp = tempfile::tempdir().unwrap();
        let server = Server::new(&data);
        server.set(|s| (s.stop_after, s.etag) = (Some((150_000, false)), "W/\"1\""));
        server.fetch(tmp.path()).unwrap_err();
        server.set(|s| s.stop_after = None);
        assert!(fs::read(server.fetch(tmp.path()).unwrap()).unwrap() == data);
        assert_eq!(server.last_range(), None);
    }

    #[test]
    fn a_cancelled_download_can_continue() {
        let (tmp, data) = (tempfile::tempdir().unwrap(), contents(1));
        let server = Server::new(&data);
        // Goes silent, so only the cancel can end it quickly.
        server.set(|s| s.stop_after = Some((150_000, true)));
        let cancel = AtomicBool::new(false);
        let patient = Client::new(false, Duration::from_secs(60));
        let started = Instant::now();
        let result = patient.fetch(&server.url, tmp.path(), None, &cancel, &|done, _| {
            if done == 150_000 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(2));

        server.set(|s| s.stop_after = None);
        assert!(fs::read(server.fetch(tmp.path()).unwrap()).unwrap() == data);
        assert_eq!(server.last_range().as_deref(), Some("bytes=150000-"));
    }

    #[test]
    fn a_silent_server_does_not_hang_it() {
        let tmp = tempfile::tempdir().unwrap();
        let server = Server::new(&contents(1));
        server.set(|s| s.stop_after = Some((1000, true)));
        assert!(matches!(server.fetch(tmp.path()), Err(Error::Interrupted)));
    }

    #[test]
    fn a_wrong_checksum_leaves_nothing_behind() {
        let (tmp, data) = (tempfile::tempdir().unwrap(), contents(1));
        let server = Server::new(&data);
        for wrong in [Checksum::Crc32(crc32fast::hash(&data) ^ 1), Checksum::Sha256([0; 32])] {
            assert!(matches!(server.fetch_checked(tmp.path(), Some(wrong)), Err(Error::Damaged)));
            assert!(names(tmp.path()).is_empty());
        }
    }

    #[test]
    fn says_what_went_wrong() {
        let tmp = tempfile::tempdir().unwrap();
        let server = Server::new(b"x");
        let fetch = |client: Client, url: &str| client.fetch(url, tmp.path(), None, &AtomicBool::new(false), &|_, _| {}).unwrap_err();
        assert!(matches!(fetch(client(), &server.url.replace("core.zip", "nope.zip")), Error::NotFound));

        // A port nothing listens on.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(matches!(fetch(client(), &format!("http://127.0.0.1:{port}/core.zip")), Error::Offline));
        assert!(names(tmp.path()).is_empty(), "no empty file is left");
        // Only https outside tests.
        assert!(matches!(fetch(Client::https(), &server.url), Error::Other(_)));
        assert!(server.ranges.lock().unwrap().iter().all(Option::is_none));
        assert!(matches!(fetch(client(), "http://127.0.0.1/"), Error::Other(_)));
    }

    #[test]
    fn reads_small_text_and_sizes() {
        let cancel = AtomicBool::new(false);
        let server = Server::new(b"a list");
        assert_eq!(client().text(&server.url, &cancel).unwrap(), "a list");
        assert_eq!(client().size(&server.url, &cancel).unwrap(), Some(6));
        let nope = server.url.replace("core.zip", "nope.zip");
        assert!(matches!(client().text(&nope, &cancel), Err(Error::NotFound)));
        assert!(matches!(client().size(&nope, &cancel), Err(Error::NotFound)));
        server.set(|s| s.file = vec![b'x'; MOST_TEXT + 1]);
        assert!(matches!(client().text(&server.url, &cancel), Err(Error::Damaged)));
    }

    #[test]
    fn a_full_disk_is_its_own_error() {
        let mut full = File::options().write(true).open("/dev/full").unwrap();
        let err = Error::from(full.write_all(b"x").unwrap_err());
        assert!(matches!(err, Error::NoSpace), "{err}");
    }

    #[test]
    fn one_download_of_a_file_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let server = Server::new(b"x");
        let other = File::create(tmp.path().join("core.zip.part")).unwrap();
        other.lock().unwrap();
        assert!(matches!(server.fetch(tmp.path()), Err(Error::Busy)));
        assert_eq!(names(tmp.path()), ["core.zip.part"], "the other one's file stays");
        drop(other);
        server.fetch(tmp.path()).unwrap();
    }

    fn zip_with(path: &Path, add: impl FnOnce(&mut zip::ZipWriter<File>)) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        add(&mut zip);
        zip.finish().unwrap();
    }

    #[test]
    fn unpacks_and_installs() {
        let tmp = tempfile::tempdir().unwrap();
        let zip = tmp.path().join("a.zip");
        zip_with(&zip, |zip| {
            zip.start_file("bin/emulator", SimpleFileOptions::default().unix_permissions(0o4777)).unwrap();
            zip.write_all(b"new").unwrap();
            zip.start_file("core.so", SimpleFileOptions::default().unix_permissions(0o444)).unwrap();
            zip.write_all(b"new").unwrap();
        });
        let place = tmp.path().join("cores");
        let dir = unpack(&zip, &place, &AtomicBool::new(false)).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&dir.path().join("bin/emulator")), 0o755);
        assert_eq!(mode(&dir.path().join("core.so")), 0o644);

        let core = place.join("core.so");
        fs::write(&core, "old").unwrap();
        install(&dir.path().join("core.so"), &core).unwrap();
        assert_eq!(fs::read(&core).unwrap(), b"new");
        let program = tmp.path().join("emulators/emulator/1.0");
        install(&dir.path().join("bin"), &program).unwrap();
        assert!(program.join("emulator").is_file());
        drop(dir);
        assert_eq!(names(&place), ["core.so"], "the temporary folder is gone");
    }

    #[test]
    fn refuses_entries_outside_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let place = tmp.path().join("place");
        let options = SimpleFileOptions::default();
        let zip = tmp.path().join("a.zip");
        let refused = |what: &str| {
            assert!(matches!(unpack(&zip, &place, &AtomicBool::new(false)), Err(Error::Damaged)), "{what}");
            assert!(names(&place).is_empty(), "{what}");
            assert_eq!(names(tmp.path()), ["a.zip", "place"], "{what}");
        };
        zip_with(&zip, |zip| {
            zip.start_file("fine", options).unwrap();
            zip.start_file("../../evil", options).unwrap();
        });
        refused("climbs out");
        zip_with(&zip, |zip| zip.add_symlink("link", "/tmp", options).unwrap());
        refused("a link");
    }

    #[test]
    fn a_damaged_zip_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (zip, place) = (tmp.path().join("a.zip"), tmp.path().join("place"));
        let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip_with(&zip, |zip| {
            zip.start_file("core.so", stored).unwrap();
            zip.write_all(b"some contents").unwrap();
        });
        let good = fs::read(&zip).unwrap();
        let mut flipped = good.clone();
        let at = good.windows(4).position(|w| w == b"some").unwrap();
        flipped[at] ^= 1;
        for bad in [&flipped[..], &good[..good.len() / 2], b"<html>not a zip</html>"] {
            fs::write(&zip, bad).unwrap();
            assert!(matches!(unpack(&zip, &place, &AtomicBool::new(false)), Err(Error::Damaged)));
            assert!(names(&place).is_empty());
        }
        fs::write(&zip, good).unwrap();
        assert!(matches!(unpack(&zip, &place, &AtomicBool::new(true)), Err(Error::Cancelled)));
        assert!(names(&place).is_empty());
    }
}
