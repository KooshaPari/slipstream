//! The check itself: `SO_PEERCRED`, `/proc/<pid>/{exe,comm}`, and `lstat`-before-`connect`.
//!
//! Nothing here trusts a string the peer chose. Identity comes from the executable image: the
//! kernel's `SO_PEERCRED` pid, and `/proc/<pid>/exe` resolved to a realpath whose inode is the one
//! the kernel holds open for that pid. `comm` is carried for diagnostics only and never decides
//! anything, because it is a 15-byte name the peer chooses for itself (`PR_SET_NAME`).

use anyhow::{bail, Context, Result};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wayland_client::Connection;

/// The `/proc` mount, for callers with no reason to read another tree.
///
/// Tests point [`peer_identity`] at a fixture tree *explicitly* rather than through an environment
/// variable: an override that a process can inherit is an override an attacker can inherit too.
pub const DEFAULT_PROC_ROOT: &str = "/proc";

/// [`DEFAULT_PROC_ROOT`] as a path.
pub fn default_proc_root() -> &'static Path {
    Path::new(DEFAULT_PROC_ROOT)
}

/// Which process may sit behind the socket the caller is about to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerRule {
    /// KWin itself. For protocols only KWin implements (`zkde_screencast_unstable_v1`,
    /// `org_kde_kwin_fake_input`): anything else answering there is an impostor, because the host
    /// is about to hand it a virtual output or raw input.
    KWin,
    /// Any process of our own uid with a real executable image. For protocol families several
    /// compositors implement (`ext_data_control_v1`, `zwlr_virtual_pointer_v1`,
    /// `zwlr_screencopy_manager_v1`), where an executable-name allowlist would refuse a legitimate
    /// compositor — and a name allowlist is not a security boundary anyway.
    SameUid,
}

/// What the kernel recorded about the peer at `connect(2)` time (`SO_PEERCRED`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    /// Peer's process id as the kernel recorded it.
    pub pid: i32,
    /// Peer's effective uid.
    pub uid: u32,
    /// Peer's effective gid.
    pub gid: u32,
}

/// What `/proc/<pid>` says the peer process is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    /// The pid the entry was read for.
    pub pid: i32,
    /// Owner of the `/proc/<pid>` directory — the process's real uid, from the kernel.
    pub uid: u32,
    /// Resolved `/proc/<pid>/exe`: the executable image the process is running.
    pub exe: PathBuf,
    /// `/proc/<pid>/comm`, capped by the kernel at 15 bytes. Advisory only (see module docs).
    pub comm: String,
}

impl PeerIdentity {
    /// A short diagnostic name. The full path can be a caller-chosen filesystem layout detail, so
    /// logs use the file name.
    pub fn exe_name(&self) -> String {
        self.exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<unknown>".into())
    }
}

/// This process's real uid.
fn own_uid() -> u32 {
    // SAFETY: `getuid` takes no arguments, reads no memory and cannot fail; it only reports this
    // process's real uid. Used to compare against a peer credential, so a wrong value can only
    // cause a refusal, never an acceptance of a foreign process.
    unsafe { libc::getuid() }
}

#[cfg(test)]
/// This process's real gid, for building synthetic credentials in tests.
fn own_gid() -> u32 {
    // SAFETY: `getgid` takes no arguments, reads no memory and cannot fail; it only reports this
    // process's real gid, which the peer checks never consult.
    unsafe { libc::getgid() }
}

/// Peer credentials from `SO_PEERCRED`, or `None` when the socket is not a Unix stream that
/// reports them. A `pid` the kernel cannot attribute (0) is treated as unavailable.
pub fn peer_credentials(stream: &UnixStream) -> Option<PeerCredentials> {
    peer_credentials_fd(stream.as_raw_fd())
}

/// Peer credentials for a raw descriptor, without taking ownership of it.
///
/// The inherited `WAYLAND_SOCKET` descriptor is checked this way *before* it is wrapped in a
/// `UnixStream`: a malformed value must not become an `OwnedFd` that closes some unrelated
/// descriptor when it is dropped.
pub fn peer_credentials_fd(fd: RawFd) -> Option<PeerCredentials> {
    // SAFETY: `libc::ucred` is plain-old-data (integer fields), so all-zero is a valid initial
    // value; `getsockopt` below overwrites it on success and the fields are only read when the
    // call reports success and a full-sized struct was written.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a live, correctly aligned `libc::ucred`; `len` is its exact byte size, and
    // `getsockopt` writes only within that object. `SO_PEERCRED` reads no user-supplied option
    // buffer, and a descriptor that is not a connected Unix socket simply reports failure (it is
    // not closed or otherwise modified here).
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 || (len as usize) < std::mem::size_of::<libc::ucred>() || cred.pid <= 0 {
        return None;
    }
    Some(PeerCredentials {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// Read `/proc/<pid>/{exe,comm}` and the directory owner from `proc_root`.
///
/// `None` means the entry could not be read (no such process, `hidepid`, a race with exit). Callers
/// must treat that as a refusal rather than as "nothing to check".
pub fn peer_identity(pid: i32, proc_root: &Path) -> Option<PeerIdentity> {
    let dir = proc_root.join(pid.to_string());
    let uid = std::fs::metadata(&dir).ok()?.uid();
    let exe = resolve_exe(&dir.join("exe"))?;
    let comm = std::fs::read_to_string(dir.join("comm"))
        .map(|c| c.trim().to_string())
        .unwrap_or_default();
    Some(PeerIdentity {
        pid,
        uid,
        exe,
        comm,
    })
}

/// Resolve `<proc>/<pid>/exe` to the image the kernel is executing, or `None` when the three facts
/// that name an executable disagree.
///
/// `exe` is a symlink in a tree the peer can influence, so a file name is not identity: a process
/// can `exec` a symlink called `kwin_wayland` that points at anything. The name is therefore taken
/// from the path *after* every symlink component is resolved (`realpath`), and that path must name
/// the very inode the kernel holds open for this pid. A script is refused outright: for a script
/// the kernel's `exe` is its interpreter and the script text is peer-chosen data, so accepting one
/// would hand the decision back to a name the peer controls.
///
/// A binary replaced on disk under the running process is refused too: its path no longer names
/// the running inode, and there is no second source that could re-establish which image it was.
/// Restarting the compositor restores a verifiable identity.
fn resolve_exe(proc_exe: &Path) -> Option<PathBuf> {
    // The inode the kernel actually executes. `metadata` follows the magic link and keeps working
    // for a binary that was replaced on disk, which is what makes the comparison below meaningful.
    let image = std::fs::metadata(proc_exe).ok()?;
    if !image.is_file() {
        return None;
    }
    let real = std::fs::canonicalize(proc_exe).ok()?;
    let landed = std::fs::metadata(&real).ok()?;
    // The canonical path must still be the running image. A link swapped between the two reads, or
    // a path that names a different inode than the one the kernel executes, refuses here.
    if landed.dev() != image.dev() || landed.ino() != image.ino() {
        return None;
    }
    if is_script(&real) {
        return None;
    }
    Some(real)
}

/// `true` when `path` is an interpreter script rather than a compiled image.
///
/// The shebang is the only thing that makes a file an interpreter script to `execve`, and the file
/// must be readable to be exec'd at all, so an unreadable or truncated file is refused rather than
/// guessed at.
fn is_script(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return true;
    };
    let mut magic = [0u8; 2];
    match file.read_exact(&mut magic) {
        Ok(()) => magic == *b"#!",
        Err(_) => true,
    }
}

/// `true` when `name` is a KWin executable name.
///
/// Covers `kwin_wayland`, distribution wrappers such as `kwin_wayland_wrapper`, the
/// `.kwin_wayland-wrapped` form KDE hides from process listings, the `--wayland` compatibility
/// entry point, and versioned builds.
fn is_kwin_name(name: &str) -> bool {
    let name = name.trim_start_matches('.').to_ascii_lowercase();
    name == "kwin_wayland"
        || name.starts_with("kwin_wayland-")
        || name == "kwin_wayland_wrapper"
        || name == "kwin_x11"
}

/// Interpreters a KWin image check refuses explicitly.
///
/// A compositor is a compiled binary, so an interpreter image can never be KWin — and its `comm`
/// is the peer's own `PR_SET_NAME` choice, which is exactly the spoofable name this check removed.
///
/// Only the tests name an interpreter now: production decides on the resolved image realpath (see
/// [`image_is_kwin`]), and an interpreter's `exe` simply fails the KWin-name and prefix checks.
#[cfg(test)]
fn is_interpreter(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "ksh"
            | "zsh"
            | "fish"
            | "python"
            | "python3"
            | "perl"
            | "env"
            | "toybox"
            | "busybox"
    ) || name.starts_with("python3.")
}

/// Install roots a compositor image is allowed to be executed from.
///
/// A name alone is not identity: any same-uid process can `exec` a copy of KWin from a directory it
/// controls, so the resolved realpath must also lie under a root only a privileged installer writes
/// to. A build tree, a temp directory or an attacker's `$HOME` is therefore refused even when the
/// file is named `kwin_wayland`.
const TRUSTED_INSTALL_PREFIXES: &[&str] = &[
    "/nix/store/",
    "/usr/bin/",
    "/usr/lib/",
    "/usr/libexec/",
    "/usr/local/bin/",
    "/bin/",
];

/// Whether the resolved image path lives under a trusted install prefix.
///
/// `path` is the canonical realpath produced by [`resolve_exe`], so every symlink component has
/// already been resolved and a prefix match on the string cannot be spoofed by a `..` segment.
fn is_trusted_install_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let text = path.to_string_lossy();
    if TRUSTED_INSTALL_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return true;
    }
    #[cfg(test)]
    {
        // Tests materialise a real image under a temp root (they cannot write `/usr/bin` without
        // root). Registering that root stands in for an install prefix; the file and realpath
        // checks that decide acceptance are identical to production.
        if let Ok(roots) = TEST_TRUSTED_ROOTS.lock() {
            if roots.iter().any(|root| path.starts_with(root)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
/// Extra install roots the tests may treat as trusted (see [`is_trusted_install_path`]).
static TEST_TRUSTED_ROOTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Whether the peer's *image* is KWin.
///
/// Three facts must agree, and `comm` is never one of them: it is a 15-byte string the peer sets
/// with `PR_SET_NAME`, so letting it decide — even "on top of" a verified uid — would let any
/// same-uid process claim the compositor role by naming itself `kwin_wayland`. The decision rests
/// on the resolved `/proc/<pid>/exe` realpath: its basename must be a KWin name, it must be a
/// regular file, and it must sit under a trusted install prefix. An interpreter is refused because
/// its `exe` is the interpreter, never KWin, so the old interpreter/`comm` fallback is gone.
fn image_is_kwin(identity: &PeerIdentity) -> bool {
    is_kwin_name(&identity.exe_name())
        && identity.exe.is_file()
        && is_trusted_install_path(&identity.exe)
}

/// Apply the caller's rule to a peer, or explain why it is refused.
///
/// Credential and process-table uid must agree with each other *and* with this process; that is the
/// part no peer can forge. The image check then decides which same-uid process is acceptable.
pub fn peer_allowed(
    credentials: &PeerCredentials,
    identity: &PeerIdentity,
    rule: PeerRule,
) -> Result<()> {
    if credentials.pid != identity.pid {
        bail!(
            "credential pid {} does not match the /proc entry read for {}",
            credentials.pid,
            identity.pid
        );
    }
    let us = own_uid();
    if credentials.uid != us {
        bail!(
            "peer uid {} is not this process's uid {}",
            credentials.uid,
            us
        );
    }
    if identity.uid != credentials.uid {
        bail!(
            "peer credential uid {} disagrees with /proc/<pid> owner {}",
            credentials.uid,
            identity.uid
        );
    }
    match rule {
        PeerRule::SameUid => Ok(()),
        PeerRule::KWin if image_is_kwin(identity) => Ok(()),
        PeerRule::KWin => bail!(
            "peer executable {} is not a KWin image (comm {:?})",
            identity.exe.display(),
            identity.comm
        ),
    }
}

/// Whether `pid` may sit behind a socket, judged only from `/proc/<pid>` — no socket needed.
///
/// Used for diagnostics and tests; on a live connection the credential itself always comes from
/// `SO_PEERCRED` (see [`connect_verified`]).
pub fn peer_is(pid: i32, rule: PeerRule, proc_root: &Path) -> bool {
    let Some(identity) = peer_identity(pid, proc_root) else {
        return false;
    };
    let credentials = PeerCredentials {
        pid: identity.pid,
        uid: identity.uid,
        gid: 0,
    };
    peer_allowed(&credentials, &identity, rule).is_ok()
}

/// Resolve the Wayland socket named by the process environment, without connecting.
///
/// Absolute `WAYLAND_DISPLAY` wins outright; a relative one joins `XDG_RUNTIME_DIR`. `None` when
/// either is missing, the display name is empty, or a *relative* `XDG_RUNTIME_DIR` would have to be
/// joined — the caller decides whether that is fatal.
///
/// The relative-runtime-dir refusal is deliberate: the XDG base-directory spec requires
/// `XDG_RUNTIME_DIR` to be absolute, and joining a relative one would root the socket path at
/// whatever this process's working directory happens to be, making a caller-controlled tree the
/// runtime root.
pub fn env_socket_path() -> Option<PathBuf> {
    resolve_env_socket(
        std::env::var_os("WAYLAND_DISPLAY"),
        std::env::var_os("XDG_RUNTIME_DIR"),
    )
}

/// The pure half of [`env_socket_path`]: same rules, but fed the two variables explicitly so the
/// relative/absolute decisions are unit-testable without mutating the process environment.
fn resolve_env_socket(
    display: Option<std::ffi::OsString>,
    runtime: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let display = PathBuf::from(display?);
    if display.as_os_str().is_empty() {
        return None;
    }
    if display.is_absolute() {
        return Some(display);
    }
    let runtime = PathBuf::from(runtime?);
    if !runtime.is_absolute() {
        tracing::debug!("XDG_RUNTIME_DIR is not absolute; ignoring the environment Wayland socket");
        return None;
    }
    Some(runtime.join(display))
}

/// How long a compositor socket may take to complete a connection.
///
/// `connect(2)` on a Unix stream blocks while the peer's accept queue is full, so a listener that
/// never accepts — a squatter holding the path, or a compositor whose event loop has wedged —
/// would otherwise park the host in a call that cannot be bounded from outside. Five seconds is
/// long enough for a loaded compositor and short enough that a wedged one is reported, not waited
/// on.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Why [`connect_bounded`] did not produce a stream.
#[derive(Debug)]
pub enum ConnectError {
    /// The socket did not complete the connection within the deadline.
    Timeout {
        /// The deadline that elapsed.
        waited: Duration,
    },
    /// The address could not be built, or the socket could not be connected.
    Io(std::io::Error),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout { waited } => write!(f, "connect timed out after {waited:?}"),
            Self::Io(error) => write!(f, "connect failed: {error}"),
        }
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Timeout { .. } => None,
            Self::Io(error) => Some(error),
        }
    }
}

/// Connect to the Unix socket at `path`, giving up after `timeout`.
///
/// `UnixStream::connect` is unbounded: on a Unix stream socket `connect(2)` waits for the peer to
/// accept once its backlog is full. This opens the socket non-blocking, drives the connect with
/// `poll(2)` until the deadline, and only then hands back a blocking `UnixStream` — which is the
/// mode `wayland-client` expects.
pub fn connect_bounded(
    path: &Path,
    timeout: Duration,
) -> std::result::Result<UnixStream, ConnectError> {
    let (addr, addr_len) = unix_addr(path)?;
    // SAFETY: `socket(2)` with `SOCK_STREAM | SOCK_CLOEXEC` on `AF_UNIX` allocates one descriptor
    // and touches no caller memory. `SOCK_CLOEXEC` is atomic with creation, so no child forked
    // concurrently can inherit this socket.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(ConnectError::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: `fd` was just returned by `socket(2)` above and nothing else owns it, so taking
    // ownership is correct; every early return below closes it exactly once.
    let owned: OwnedFd = unsafe { OwnedFd::from_raw_fd(fd) };
    set_nonblocking(owned.as_raw_fd(), true)?;
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: `addr` is a live `sockaddr_un` whose family and path bytes were written by
        // `unix_addr`, and `addr_len` is that value's true length; `connect` reads only that many
        // bytes and no caller memory.
        let rc = unsafe {
            libc::connect(
                owned.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                addr_len,
            )
        };
        if rc == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EISCONN) => break,
            // `EAGAIN` is the Unix-socket form of "the accept queue is full, ask again"; the other
            // two are the pending-connect answers for other socket families.
            Some(libc::EAGAIN) | Some(libc::EINPROGRESS) | Some(libc::EALREADY) => {}
            _ => return Err(ConnectError::Io(error)),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ConnectError::Timeout { waited: timeout });
        }
        let mut pfd = libc::pollfd {
            fd: owned.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let millis = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
        // SAFETY: `pfd` is one live `pollfd` and the count is 1, so `poll` writes only into it.
        let ready = unsafe { libc::poll(&mut pfd, 1, millis) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(ConnectError::Io(error));
        }
        if ready == 0 {
            return Err(ConnectError::Timeout { waited: timeout });
        }
        // A pending error shows up in `revents` even while the queue is still full, so `SO_ERROR`
        // decides whether this is "not accepted yet" or a real refusal.
        if pfd.revents & libc::POLLERR != 0 {
            match socket_error(owned.as_raw_fd())? {
                0 | libc::EAGAIN | libc::EINPROGRESS | libc::EALREADY => {}
                errno => return Err(ConnectError::Io(std::io::Error::from_raw_os_error(errno))),
            }
        }
        // Back off instead of spinning: a full accept queue reports writability without making
        // progress, so a tight loop would burn a core for the whole deadline.
        std::thread::sleep(Duration::from_millis(1));
    }
    set_nonblocking(owned.as_raw_fd(), false)?;
    // SAFETY: `owned` is the sole owner of this now-connected descriptor; `into_raw_fd` releases
    // it exactly once and the returned `UnixStream` becomes its only owner.
    Ok(unsafe { UnixStream::from_raw_fd(owned.into_raw_fd()) })
}

/// Build the `sockaddr_un` for `path`, refusing a name no Unix address can hold.
fn unix_addr(
    path: &Path,
) -> std::result::Result<(libc::sockaddr_un, libc::socklen_t), ConnectError> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `sockaddr_un` is plain-old-data; all-zero is a valid initial value and both fields
    // read below are written first.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() {
        return Err(ConnectError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "socket path is empty or longer than a Unix address",
        )));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in addr.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let len = std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1;
    Ok((addr, len as libc::socklen_t))
}

/// Set or clear `O_NONBLOCK` on `fd`.
fn set_nonblocking(fd: RawFd, nonblocking: bool) -> std::result::Result<(), ConnectError> {
    // SAFETY: `fcntl` with `F_GETFL` reads only this descriptor's status flag word; `fd` is live
    // for the caller and no caller memory is involved.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(ConnectError::Io(std::io::Error::last_os_error()));
    }
    let updated = if nonblocking {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    // SAFETY: as above; `F_SETFL` only stores `updated` into the descriptor's status flag word,
    // and `updated` keeps every flag that was already set apart from `O_NONBLOCK`.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, updated) };
    if rc < 0 {
        return Err(ConnectError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// The pending socket error for `fd` (`SO_ERROR`), which `poll` reports without naming.
fn socket_error(fd: RawFd) -> std::result::Result<i32, ConnectError> {
    let mut errno: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `errno` is a live `c_int`, `len` is its exact byte size, and `getsockopt` writes only
    // within that object; `SO_ERROR` reads no caller-supplied option buffer.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&mut errno as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(ConnectError::Io(std::io::Error::last_os_error()));
    }
    Ok(errno)
}

/// Connect to `path` and hand out the connection only if the peer passes `rule`.
///
/// `Ok(None)` means "this candidate is unusable" and the caller moves on: the path does not exist,
/// is a symlink (a planted link must not be followed), is not a socket, is owned by another uid,
/// did not complete the connection within [`CONNECT_TIMEOUT`], or the peer behind it failed
/// authentication. Only a real error from building the Wayland connection is returned as `Err`.
///
/// The connect itself is bounded, so a socket that accepts the request and never completes it
/// costs one deadline instead of the caller's whole process.
pub fn connect_verified(
    path: &Path,
    rule: PeerRule,
    proc_root: &Path,
    what: &str,
) -> Result<Option<Connection>> {
    // `symlink_metadata` is `lstat`: it reports the link itself, so a link at the socket path is
    // visible here instead of being silently followed into a peer-chosen target.
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            tracing::warn!(errno = ?error.raw_os_error(), "{what} is not present");
            return Ok(None);
        }
    };
    if meta.file_type().is_symlink() {
        tracing::warn!(socket = %socket_name(path), "{what} is a symlink; refusing to follow it");
        return Ok(None);
    }
    if !meta.file_type().is_socket() {
        tracing::warn!(socket = %socket_name(path), "{what} is not a socket");
        return Ok(None);
    }
    if meta.uid() != own_uid() {
        tracing::warn!(socket = %socket_name(path), "{what} is owned by another uid");
        return Ok(None);
    }
    let stream = match connect_bounded(path, CONNECT_TIMEOUT) {
        Ok(stream) => stream,
        // A connect that never completes means this candidate is unusable, not that the caller
        // should stop looking: candidates exist precisely so a squatter holding one slot cannot
        // deny the next. The deadline still bounds how long that squatter can cost.
        Err(ConnectError::Timeout { waited }) => {
            tracing::warn!(
                socket = %socket_name(path),
                ?waited,
                "{what} did not accept the connection"
            );
            return Ok(None);
        }
        Err(ConnectError::Io(error)) => {
            // errno only: the socket name can itself be a caller-chosen temp path.
            tracing::warn!(errno = ?error.raw_os_error(), "{what} connect failed");
            return Ok(None);
        }
    };
    match authenticate(&stream, rule, proc_root, what, path) {
        Ok(()) => Ok(Some(
            Connection::from_socket(stream)
                .with_context(|| format!("Wayland socket {}", path.display()))?,
        )),
        Err(reason) => {
            tracing::warn!(socket = %socket_name(path), "{what} rejected: {reason}");
            Ok(None)
        }
    }
}

/// Apply the credential + identity checks to a connected stream.
fn authenticate(
    stream: &UnixStream,
    rule: PeerRule,
    proc_root: &Path,
    what: &str,
    path: &Path,
) -> std::result::Result<(), String> {
    let Some(credentials) = peer_credentials(stream) else {
        return Err(format!("{what} peer credentials unavailable"));
    };
    authenticate_with(credentials, rule, proc_root, what)?;
    tracing::debug!(socket = %socket_name(path), "Wayland peer authenticated");
    Ok(())
}

/// Apply the identity half of the check to credentials already read from the descriptor.
fn authenticate_with(
    credentials: PeerCredentials,
    rule: PeerRule,
    proc_root: &Path,
    what: &str,
) -> std::result::Result<(), String> {
    let Some(identity) = peer_identity(credentials.pid, proc_root) else {
        return Err(format!(
            "{what} peer {} has no readable /proc identity",
            credentials.pid
        ));
    };
    peer_allowed(&credentials, &identity, rule).map_err(|error| format!("{error:#}"))
}

/// Connect to the compositor the process environment names, authenticated.
///
/// Both launch styles are covered: `WAYLAND_SOCKET` (an inherited connected fd, which
/// `wayland_client::Connection::connect_to_env` would take with no peer check at all) and
/// `WAYLAND_DISPLAY` + `XDG_RUNTIME_DIR`.
pub fn connect_env(rule: PeerRule, proc_root: &Path) -> Result<Connection> {
    if let Some(fd) = std::env::var_os("WAYLAND_SOCKET") {
        return connect_inherited_fd(&fd, rule, proc_root);
    }
    let path = env_socket_path().context(
        "no Wayland socket in the environment (WAYLAND_DISPLAY / XDG_RUNTIME_DIR are unset)",
    )?;
    match connect_verified(&path, rule, proc_root, "environment socket")? {
        Some(connection) => Ok(connection),
        None => bail!("the environment-named Wayland socket failed authentication"),
    }
}

/// Set by whichever connection attempt adopts the inherited `WAYLAND_SOCKET` descriptor.
///
/// Reading and removing an environment variable is not atomic, so two concurrent [`connect_env`]
/// calls can both observe the value and both wrap the same descriptor number in an owning
/// `UnixStream`. The first drop would then close a descriptor the second still believes it owns —
/// the launcher's compositor socket, out from under a live session. This flag makes exactly one
/// attempt the winner; a loser fails closed instead of taking ownership of a descriptor it must not
/// close (or use) a second time.
static INHERITED_FD_ADOPTED: AtomicBool = AtomicBool::new(false);

/// Claim the right to adopt the inherited descriptor, or report that another attempt already did.
fn claim_inherited_fd() -> Result<()> {
    if INHERITED_FD_ADOPTED.swap(true, Ordering::SeqCst) {
        bail!("WAYLAND_SOCKET was already adopted by an earlier connection attempt");
    }
    Ok(())
}

/// Mark `fd` close-on-exec.
///
/// The adopted compositor socket is a live, authenticated connection to KWin (or the session
/// compositor) for the rest of the process's life; without `FD_CLOEXEC` every child this process
/// `exec`s inherits it and can speak the host's Wayland session (`exit(2)`-style fd leak). Rust's
/// `UnixStream::connect` sets this on sockets it opens itself; a descriptor that arrives from the
/// launcher does not.
fn set_cloexec(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `fcntl` with `F_GETFD`/`F_SETFD` reads and writes only this descriptor's own flag
    // word; `fd` is a live descriptor supplied by the caller and no user memory is involved.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if flags & libc::FD_CLOEXEC != 0 {
        return Ok(());
    }
    // SAFETY: as above; `F_SETFD` only stores `arg` into the descriptor's flag word, and
    // `flags | FD_CLOEXEC` preserves every flag that was already set.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Authenticate and adopt the connected socket passed in `WAYLAND_SOCKET`.
///
/// Three things happen before the descriptor is used. A process-wide claim (see
/// [`INHERITED_FD_ADOPTED`]) makes exactly one attempt the owner, because removing the variable is
/// not atomic and cannot do that by itself. `FD_CLOEXEC` is set so the authenticated compositor
/// socket is not inherited across `exec`. Only then is ownership taken with `from_raw_fd`, matching
/// `wayland-client`'s own contract for this variable; an authentication failure drops the stream
/// (closing the fd once) and returns an error.
fn connect_inherited_fd(
    fd: &std::ffi::OsStr,
    rule: PeerRule,
    proc_root: &Path,
) -> Result<Connection> {
    claim_inherited_fd()?;
    let parsed = fd
        .to_str()
        .and_then(|text| text.parse::<i32>().ok())
        .context("WAYLAND_SOCKET is not a numeric file descriptor")?;
    std::env::remove_var("WAYLAND_SOCKET");
    // Read the credentials off the descriptor *before* claiming it: if the launcher's value is not
    // a connected Unix socket (or the number names some unrelated descriptor), this fails without
    // ever constructing the owned stream that would close it.
    let credentials = peer_credentials_fd(parsed)
        .context("WAYLAND_SOCKET is not a connected Unix socket with peer credentials")?;
    if let Err(error) = set_cloexec(parsed) {
        // This attempt is the one claimed owner and the number is proven to be a connected Unix
        // socket, so closing it here cannot touch an unrelated descriptor.
        // SAFETY: as in the `from_raw_fd` below — owned by this attempt, closed exactly once here.
        unsafe {
            libc::close(parsed);
        }
        return Err(anyhow::Error::from(error)).context("mark WAYLAND_SOCKET close-on-exec");
    }
    // SAFETY: `WAYLAND_SOCKET` carries a connected socket the launcher handed this process, and
    // taking ownership of it exactly once is this variable's documented contract. The number is
    // proven to be a connected Unix socket above, the claim above makes this the only owner, and
    // the peer is authenticated below before the connection is used; on that failure the stream is
    // dropped, closing the descriptor once.
    let stream = unsafe { UnixStream::from_raw_fd(parsed) };
    authenticate_with(credentials, rule, proc_root, "WAYLAND_SOCKET")
        .map_err(anyhow::Error::msg)?;
    Connection::from_socket(stream).context("inherited Wayland socket")
}

/// The socket's file name, for logs that must not leak local filesystem layout.
fn socket_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<socket>".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The bytes `execve` dispatches as a compiled image, so a fixture file is not mistaken for a
    /// script.
    const ELF_MAGIC: &[u8] = b"\x7fELF\x02\x01\x01";

    fn set_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Treat `root` as an install prefix for this test run.
    ///
    /// The fixture cannot write a real KWin image under `/usr/bin` without root, so it registers
    /// the temp root it owns as a stand-in install prefix. Acceptance still requires a real regular
    /// file with the KWin basename at the resolved path (see [`is_trusted_install_path`]).
    fn trust_root(root: &Path) {
        let mut roots = TEST_TRUSTED_ROOTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !roots.iter().any(|known| known == root) {
            roots.push(root.to_path_buf());
        }
    }

    /// A `/proc` fixture: one pid whose `exe` link and `comm` the test controls, backed by a real
    /// file so the link resolves to an inode.
    ///
    /// Identity requires a realpath that names the running image, so a fixture pointing at an
    /// arbitrary `/usr/bin/...` string would only prove that a path which does not exist is
    /// refused. The fixture materialises the image it claims, which is what makes the spoofing
    /// cases below real cases.
    struct ProcFixture {
        root: PathBuf,
        pid: i32,
    }

    impl ProcFixture {
        /// `<root>/bin/<image>` is a regular file holding `contents`; `<root>/<pid>/exe` links to it.
        fn with_image(tag: &str, image: &str, contents: &[u8], comm: &str) -> Self {
            let pid = std::process::id() as i32;
            let root = std::env::temp_dir().join(format!("ss-wayland-{tag}-{pid}"));
            let _ = std::fs::remove_dir_all(&root);
            trust_root(&root);
            let bin = root.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let image_path = bin.join(image);
            std::fs::write(&image_path, contents).unwrap();
            set_executable(&image_path);
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(&image_path, dir.join("exe")).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            Self { root, pid }
        }

        /// A compiled-image fixture: `<root>/bin/<image>` is not a script.
        fn new(tag: &str, image: &str, comm: &str) -> Self {
            Self::with_image(tag, image, ELF_MAGIC, comm)
        }

        /// A fixture whose `exe` lands on a symlink named `link_name` that points at `target`:
        /// the shape of an impostor, a name that matches over an image that does not.
        fn linked(tag: &str, link_name: &str, target: &str, comm: &str) -> Self {
            let fixture = Self::new(tag, target, comm);
            let bin = fixture.root.join("bin");
            let link = bin.join(link_name);
            std::os::unix::fs::symlink(bin.join(target), &link).unwrap();
            let exe = fixture.exe_link();
            std::fs::remove_file(&exe).unwrap();
            std::os::unix::fs::symlink(&link, &exe).unwrap();
            fixture
        }

        fn exe_link(&self) -> PathBuf {
            self.root.join(self.pid.to_string()).join("exe")
        }

        fn image_path(&self, image: &str) -> PathBuf {
            self.root.join("bin").join(image)
        }

        fn identity(&self) -> Option<PeerIdentity> {
            peer_identity(self.pid, &self.root)
        }
    }

    impl Drop for ProcFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn own_credentials() -> PeerCredentials {
        PeerCredentials {
            pid: std::process::id() as i32,
            uid: own_uid(),
            gid: own_gid(),
        }
    }

    /// A socket `connect` can reach, in a temp dir this process owns.
    struct Listener {
        dir: PathBuf,
        path: PathBuf,
        _listener: std::os::unix::net::UnixListener,
    }

    impl Listener {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ss-wayland-sock-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("wayland-0");
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            Self {
                dir,
                path,
                _listener: listener,
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A listener whose accept queue is already full and which nothing ever accepts from.
    ///
    /// `listen(fd, 1)` bounds the queue at one, and the queue is then filled with non-blocking
    /// connects until the kernel answers `EAGAIN`. Every accepted-but-unaccepted stream is kept
    /// open here: dropping one would free its slot and make the next connect succeed.
    struct FullBacklog {
        dir: PathBuf,
        path: PathBuf,
        socket: libc::c_int,
        _queued: Vec<UnixStream>,
    }

    impl FullBacklog {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ss-wayland-full-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("wayland-0");
            let (addr, addr_len) = unix_addr(&path).unwrap();
            // SAFETY: `socket(2)` allocates one descriptor and touches no caller memory.
            let socket =
                unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
            assert!(socket >= 0, "socket: {:?}", std::io::Error::last_os_error());
            // SAFETY: `addr` is the live `sockaddr_un` built above and `addr_len` is its length;
            // `bind` reads only those bytes and writes nothing into caller memory.
            let rc =
                unsafe { libc::bind(socket, (&addr as *const libc::sockaddr_un).cast(), addr_len) };
            assert_eq!(rc, 0, "bind: {:?}", std::io::Error::last_os_error());
            // SAFETY: `socket` is bound to `path`; `listen` only changes its backlog state.
            let rc = unsafe { libc::listen(socket, 1) };
            assert_eq!(rc, 0, "listen: {:?}", std::io::Error::last_os_error());
            let queued = fill_accept_queue(&addr, addr_len);
            Self {
                dir,
                path,
                socket,
                _queued: queued,
            }
        }
    }

    /// Queue non-blocking connects until the kernel reports the queue is full.
    ///
    /// A blocking connect here would be the very hang this crate now refuses to perform, so each
    /// attempt is non-blocking: `0` means the connection is queued, `EAGAIN` means the queue is
    /// full and the next blocking connect would wait forever.
    fn fill_accept_queue(addr: &libc::sockaddr_un, addr_len: libc::socklen_t) -> Vec<UnixStream> {
        let mut queued = Vec::new();
        for _ in 0..256 {
            // SAFETY: `socket(2)` allocates one descriptor and touches no caller memory.
            let fd =
                unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
            assert!(fd >= 0, "socket: {:?}", std::io::Error::last_os_error());
            set_nonblocking(fd, true).expect("a private socket can be made non-blocking");
            // SAFETY: `addr` is the live `sockaddr_un` this test binds, `addr_len` is its length,
            // and `fd` is owned here for the duration of the call.
            let rc =
                unsafe { libc::connect(fd, (addr as *const libc::sockaddr_un).cast(), addr_len) };
            if rc == 0 {
                // SAFETY: `fd` is connected and owned by this function; the `UnixStream` becomes
                // its only owner and keeps the queued connection alive.
                queued.push(unsafe { UnixStream::from_raw_fd(fd) });
                continue;
            }
            let error = std::io::Error::last_os_error();
            // SAFETY: the connect failed, so `fd` is connected to nothing and is owned only here;
            // it is closed exactly once.
            unsafe {
                libc::close(fd);
            }
            assert_eq!(
                error.raw_os_error(),
                Some(libc::EAGAIN),
                "filling the queue must end on EAGAIN, got {error}"
            );
            break;
        }
        assert!(
            !queued.is_empty(),
            "the queue accepted nothing, so it cannot be full"
        );
        queued
    }

    impl Drop for FullBacklog {
        fn drop(&mut self) {
            // SAFETY: `socket` was created by this struct's `socket(2)` and is closed exactly once.
            unsafe {
                libc::close(self.socket);
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// An unbounded `UnixStream::connect` would sit here until the peer accepted; the bounded one
    /// reports a typed timeout at its deadline instead.
    #[test]
    fn a_connect_that_never_completes_times_out() {
        let listener = FullBacklog::new("hang");
        let deadline = Duration::from_millis(75);
        let started = Instant::now();
        let outcome = connect_bounded(&listener.path, deadline);
        let elapsed = started.elapsed();
        let Err(error) = outcome else {
            panic!("a full accept queue must not connect, got Ok");
        };
        assert!(
            matches!(error, ConnectError::Timeout { .. }),
            "expected a timeout, got {error}"
        );
        assert!(
            elapsed >= deadline,
            "the deadline is a floor, not an immediate give-up: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "the connect must be bounded, not indefinite: {elapsed:?}"
        );
    }

    #[test]
    fn a_credentialled_real_socket_is_authenticated() {
        let listener = Listener::new("ok");
        let fixture = ProcFixture::new("ok", "kwin_wayland", "kwin_wayland");
        let connection = connect_verified(&listener.path, PeerRule::KWin, &fixture.root, "test")
            .unwrap()
            .expect("an authenticated KWin peer must be accepted");
        drop(connection);
        let identity = fixture.identity().unwrap();
        assert_eq!(identity.uid, own_uid());
    }

    /// The genuine case for the identity rule alone: a compiled image named `kwin_wayland` behind a
    /// same-uid `/proc` entry is KWin, and its resolved path is what the decision was made on.
    #[test]
    fn a_real_kwin_image_is_accepted() {
        let fixture = ProcFixture::new("genuine", "kwin_wayland", "kwin_wayland");
        let identity = fixture.identity().expect("a real image has an identity");
        assert_eq!(identity.exe_name(), "kwin_wayland");
        assert_eq!(identity.exe, fixture.image_path("kwin_wayland"));
        assert!(
            is_trusted_install_path(&identity.exe),
            "the genuine image must resolve under a trusted prefix (here, the test's registered root)"
        );
        assert!(peer_allowed(&own_credentials(), &identity, PeerRule::KWin).is_ok());
    }

    /// The name matches and the image is real, but it lives outside any trusted install prefix: a
    /// same-uid process that copies KWin into a directory it controls must not become a compositor.
    #[test]
    fn a_kwin_named_image_outside_a_trusted_prefix_is_refused() {
        let pid = std::process::id() as i32;
        let root = std::env::temp_dir().join(format!("ss-wayland-untrusted-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let image = bin.join("kwin_wayland");
        std::fs::write(&image, ELF_MAGIC).unwrap();
        set_executable(&image);
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&image, dir.join("exe")).unwrap();
        std::fs::write(dir.join("comm"), "kwin_wayland\n").unwrap();
        // No `trust_root`: this root stays outside the trusted set, like an attacker's directory.
        let identity = peer_identity(pid, &root).expect("the image is a real regular file");
        assert_eq!(identity.exe_name(), "kwin_wayland");
        assert!(
            !is_trusted_install_path(&identity.exe),
            "a caller-controlled root is not a trusted install prefix"
        );
        assert!(
            peer_allowed(&own_credentials(), &identity, PeerRule::KWin).is_err(),
            "a KWin-named image outside a trusted prefix must not grant the compositor role"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_symlink_at_the_socket_path_is_refused() {
        let listener = Listener::new("link");
        let fixture = ProcFixture::new("link", "kwin_wayland", "kwin_wayland");
        let link = listener.dir.join("wayland-planted");
        std::os::unix::fs::symlink(&listener.path, &link).unwrap();
        assert!(
            connect_verified(&link, PeerRule::KWin, &fixture.root, "test")
                .unwrap()
                .is_none(),
            "a symlinked socket path must be refused, not followed"
        );
    }

    #[test]
    fn a_regular_file_at_the_socket_path_is_refused() {
        let listener = Listener::new("file");
        let fixture = ProcFixture::new("file", "kwin_wayland", "kwin_wayland");
        let file = listener.dir.join("not-a-socket");
        let mut handle = std::fs::File::create(&file).unwrap();
        handle.write_all(b"planted").unwrap();
        drop(handle);
        assert!(
            connect_verified(&file, PeerRule::KWin, &fixture.root, "test")
                .unwrap()
                .is_none()
        );
    }

    /// Blocker 2's regression: a process that names itself `kwin_wayland` in `comm` but runs some
    /// other executable is not KWin, and `comm` alone must never be enough.
    #[test]
    fn comm_alone_is_not_identity() {
        let fixture = ProcFixture::new("squat", "squatter", "kwin_wayland");
        let identity = fixture.identity().unwrap();
        let refused = peer_allowed(&own_credentials(), &identity, PeerRule::KWin);
        assert!(
            refused.is_err(),
            "comm 'kwin_wayland' over a non-KWin executable must be refused"
        );
    }

    /// The name that matches but the image that does not: `kwin_wayland` is a symlink to another
    /// binary. The canonical path is what decides, so this is refused even though the basename of
    /// the link, and `comm`, both say KWin.
    #[test]
    fn a_symlink_named_kwin_to_another_image_is_refused() {
        let fixture = ProcFixture::linked("linkexe", "kwin_wayland", "true", "kwin_wayland");
        let identity = fixture
            .identity()
            .expect("the link resolves to a real image, so there is an identity to judge");
        assert_eq!(
            identity.exe_name(),
            "true",
            "the image is the link target, not the link name"
        );
        assert!(
            peer_allowed(&own_credentials(), &identity, PeerRule::KWin).is_err(),
            "a symlink called kwin_wayland over another binary must be refused"
        );
    }

    /// A script named `kwin_wayland` whose interpreter is python. `exe` for the peer would be the
    /// interpreter, and the script text is peer-chosen data, so there is no image to authenticate.
    #[test]
    fn a_script_named_kwin_is_refused() {
        let fixture = ProcFixture::with_image(
            "script",
            "kwin_wayland",
            b"#!/usr/bin/python3\nprint('not a compositor')\n",
            "kwin_wayland",
        );
        assert!(
            fixture.identity().is_none(),
            "a shebang image must fail closed, not be treated as KWin"
        );
        assert!(!peer_is(fixture.pid, PeerRule::KWin, &fixture.root));
    }

    /// The same peer seen through an interpreter: its own `exe` is python, and its `comm` saying
    /// `kwin_wayland` must not rescue it now that the comm fallback is gone.
    #[test]
    fn an_interpreter_image_is_refused_however_it_names_itself() {
        assert!(is_interpreter("python3"));
        let fixture = ProcFixture::new("wrap", "python3", ".kwin_wayland-w");
        let identity = fixture.identity().unwrap();
        assert!(
            peer_allowed(&own_credentials(), &identity, PeerRule::KWin).is_err(),
            "an interpreter image is never a compositor, whatever comm claims"
        );
    }

    #[test]
    fn a_foreign_uid_is_refused() {
        let fixture = ProcFixture::new("uid", "kwin_wayland", "kwin_wayland");
        let identity = fixture.identity().unwrap();
        let mut credentials = own_credentials();
        credentials.uid += 1;
        assert!(peer_allowed(&credentials, &identity, PeerRule::KWin).is_err());
        assert!(peer_allowed(&credentials, &identity, PeerRule::SameUid).is_err());
    }

    #[test]
    fn a_proc_uid_mismatch_is_refused() {
        let fixture = ProcFixture::new("proc-uid", "kwin_wayland", "kwin_wayland");
        let mut identity = fixture.identity().unwrap();
        identity.uid = identity.uid.wrapping_add(1);
        assert!(peer_allowed(&own_credentials(), &identity, PeerRule::SameUid).is_err());
    }

    #[test]
    fn a_missing_executable_link_fails_closed() {
        let pid = std::process::id() as i32;
        let root = std::env::temp_dir().join(format!("ss-wayland-noexe-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(pid.to_string())).unwrap();
        std::fs::write(root.join(pid.to_string()).join("comm"), "kwin_wayland\n").unwrap();
        assert!(
            peer_identity(pid, &root).is_none(),
            "no /proc/<pid>/exe means no identity, and therefore no acceptance"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A binary replaced on disk under the running process: its path no longer names the inode the
    /// kernel executes, so the image cannot be identified and the peer is refused. Restarting the
    /// compositor restores a verifiable identity.
    #[test]
    fn a_binary_replaced_on_disk_is_refused() {
        let fixture = ProcFixture::new("replaced", "kwin_wayland", "kwin_wayland");
        assert!(fixture.identity().is_some());
        std::fs::remove_file(fixture.image_path("kwin_wayland")).unwrap();
        assert!(
            fixture.identity().is_none(),
            "a path that no longer names the running image must not identify the peer"
        );
    }

    /// The intent of this check: a non-socket descriptor reports no credentials, and the check must
    /// leave the descriptor exactly as it found it — open and usable. The write therefore happens
    /// while *both* pipe ends are still held (a closed read end would make it EPIPE, which says
    /// nothing about what the check did), and both ends are closed by this test afterwards.
    #[test]
    fn a_non_socket_fd_reports_no_credentials_and_stays_open() {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `pipe(2)` writes exactly two descriptors into the two-element array supplied.
        let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0);
        assert!(
            peer_credentials_fd(fds[0]).is_none(),
            "a pipe reports no peer credentials"
        );
        // Still open and still ours: `F_GETFD` succeeds only while the descriptor is valid, so a
        // check that closed it would show up here as EBADF rather than as a silent success.
        // SAFETY: `fcntl` with `F_GETFD` reads only this descriptor's flag word, and `fds[0]` is a
        // live descriptor created by the `pipe(2)` above.
        let flags = unsafe { libc::fcntl(fds[0], libc::F_GETFD) };
        assert!(
            flags >= 0,
            "the check must not close a descriptor it did not own (errno {:?})",
            std::io::Error::last_os_error()
        );
        let byte = [1u8];
        // SAFETY: both ends are still open, so this cannot raise SIGPIPE; `fds[1]` is live and
        // `byte` is a one-byte stack array, so the 1-byte write stays in bounds.
        let wrote = unsafe { libc::write(fds[1], byte.as_ptr().cast(), 1) };
        assert_eq!(wrote, 1, "the pipe must still be usable after the check");
        // SAFETY: both descriptors were created by the `pipe(2)` above and are owned by this test,
        // which closes each exactly once here.
        unsafe {
            assert_eq!(libc::close(fds[0]), 0);
            assert_eq!(libc::close(fds[1]), 0);
        }
    }

    /// A relative `XDG_RUNTIME_DIR` must never be joined: the join would root the socket at this
    /// process's working directory, so a caller-controlled tree would become the runtime root.
    #[test]
    fn a_relative_runtime_dir_is_refused() {
        assert_eq!(
            resolve_env_socket(
                Some(std::ffi::OsString::from("wayland-0")),
                Some(std::ffi::OsString::from("run/user/1000"))
            ),
            None,
            "a relative XDG_RUNTIME_DIR must not be used as the socket root"
        );
    }

    #[test]
    fn an_absolute_display_ignores_a_relative_runtime_dir() {
        assert_eq!(
            resolve_env_socket(
                Some(std::ffi::OsString::from("/tmp/wayland-9")),
                Some(std::ffi::OsString::from("run/user/1000"))
            ),
            Some(PathBuf::from("/tmp/wayland-9"))
        );
    }

    #[test]
    fn a_relative_display_joins_an_absolute_runtime_dir() {
        assert_eq!(
            resolve_env_socket(
                Some(std::ffi::OsString::from("wayland-0")),
                Some(std::ffi::OsString::from("/run/user/1000"))
            ),
            Some(PathBuf::from("/run/user/1000/wayland-0"))
        );
    }

    /// The adopted descriptor outlives the session and must not cross `exec`: `FD_CLOEXEC` is set
    /// before the socket is wrapped, so a child of this process cannot speak the compositor session.
    #[test]
    fn an_adopted_descriptor_is_close_on_exec() {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `socketpair(2)` writes exactly two descriptors into the two-element array; both
        // ends are owned by this test and closed exactly once at the end.
        let rc = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        assert_eq!(rc, 0);
        // The same pre-flight check `connect_inherited_fd` runs: a connected Unix socket.
        assert!(peer_credentials_fd(fds[0]).is_some());
        set_cloexec(fds[0]).unwrap();
        // SAFETY: `fcntl` reads the descriptor flags of `fds[0]`, a live descriptor owned here.
        let flags = unsafe { libc::fcntl(fds[0], libc::F_GETFD) };
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "an adopted compositor socket must be close-on-exec"
        );
        // SAFETY: both ends were created by the `socketpair(2)` above and are owned by this test,
        // which closes each exactly once.
        unsafe {
            assert_eq!(libc::close(fds[0]), 0);
            assert_eq!(libc::close(fds[1]), 0);
        }
    }

    /// Reading and removing `WAYLAND_SOCKET` is not atomic, so exactly one attempt may adopt the
    /// descriptor; a second must fail closed rather than double-own (and double-close) the number.
    #[test]
    fn the_inherited_fd_has_a_single_winner() {
        assert!(claim_inherited_fd().is_ok(), "the first attempt claims it");
        let second = claim_inherited_fd();
        assert!(second.is_err(), "a second attempt must not adopt it again");
        assert!(
            format!("{:#}", second.unwrap_err()).contains("already adopted"),
            "the refusal explains itself"
        );
    }
}
