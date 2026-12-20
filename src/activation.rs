//! Consume the supervisor's activation environment once, before starting threads.
use super::{ServerCli, host::Supervisor};
use socket2::{Socket, Type};
use std::{
    env, io,
    os::{
        fd::FromRawFd,
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
};

#[allow(unsafe_code)]
pub(super) fn capture(cli: &ServerCli) -> Result<Supervisor, Box<dyn std::error::Error>> {
    let mut supervisor = Supervisor::default();
    let pid = env::var("LISTEN_PID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok());
    let count = env::var("LISTEN_FDS").ok();
    let notify = env::var_os("NOTIFY_SOCKET");
    for key in [
        "LISTEN_PID",
        "LISTEN_FDS",
        "LISTEN_FDNAMES",
        "NOTIFY_SOCKET",
    ] {
        // SAFETY: main calls capture once before tracing, Tokio, or worker startup.
        unsafe {
            env::remove_var(key);
        }
    }
    if pid == Some(std::process::id())
        && let Some(count) = count
    {
        let count = count.parse::<i32>()?;
        if !(0..=2).contains(&count) {
            return Err("expected at most one TCP and one Unix listener".into());
        }
        if count > 0 && (cli.public || cli.port.is_some()) {
            return Err("activation conflicts with --public or --port".into());
        }
        for fd in 3..3 + count {
            // SAFETY: F_GETFD takes only this descriptor; a failed probe must
            // never construct an owning handle for an invalid descriptor.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
                return Err(io::Error::last_os_error().into());
            }
            // SAFETY: the LISTEN_PID contract transfers exclusive ownership
            // of the contiguous descriptors starting at 3 to this process.
            let socket = unsafe { Socket::from_raw_fd(fd) };
            socket.set_cloexec(true)?;
            if socket.r#type()? != Type::STREAM || !socket.is_listener()? {
                return Err("activation requires listening streams".into());
            }
            let addr = socket.local_addr()?;
            if let Some(tcp) = addr.as_socket() {
                if !tcp.ip().is_loopback() || cli.zero_tcp || supervisor.listeners.tcp.is_some() {
                    return Err("invalid or duplicate activation TCP listener".into());
                }
                supervisor.listeners.tcp = Some(socket.into());
            } else if addr.as_pathname().is_some_and(|path| path.is_absolute())
                && supervisor.listeners.local.is_none()
            {
                supervisor.listeners.local = Some(socket.into());
            } else {
                return Err("invalid or duplicate activation Unix listener".into());
            }
        }
    }
    if let Some(path) = notify {
        let addr = if let Some(name) = path.as_bytes().strip_prefix(b"@") {
            SocketAddr::from_abstract_name(name)?
        } else {
            SocketAddr::from_pathname(path)?
        };
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        supervisor.notify = Some(Box::new(move |message| {
            if let Err(error) = socket.send_to_addr(message.as_bytes(), &addr) {
                tracing::warn!(%error,"supervisor notification failed");
            }
        }));
    }
    Ok(supervisor)
}
