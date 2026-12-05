//! A pseudo-terminal with a child process in its own session on the far side.

use std::{
    ffi::OsString,
    io,
    os::fd::{AsFd, OwnedFd},
    process::Stdio,
};

use rustix::{
    fs::{Mode, OFlags},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{Winsize, tcsetwinsize},
};
use tokio::{
    io::{Interest, unix::AsyncFd},
    process::{Child, Command},
};

/// What to run in the terminal.
#[derive(Debug, Clone)]
pub(crate) struct Launch {
    /// Program, then its arguments.
    pub(crate) argv: Vec<String>,
    /// Variables set for the child, on top of the bridge's own environment.
    pub(crate) env: Vec<(String, OsString)>,
}

/// The controlling side of a pseudo-terminal, non-blocking. Reads and writes may run at the same
/// time from different tasks.
#[derive(Debug)]
pub(crate) struct Pty {
    master: AsyncFd<OwnedFd>,
}

/// Starts `launch` on a new pseudo-terminal of `cols` × `rows` cells. The child leads a new
/// session with the terminal as its controlling terminal, so closing the [`Pty`] hangs it up.
pub(crate) fn spawn(launch: &Launch, cols: u16, rows: u16) -> io::Result<(Pty, Child)> {
    let (program, args) = launch
        .argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;

    #[cfg(target_os = "linux")]
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    #[cfg(not(target_os = "linux"))]
    let master = {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        rustix::io::ioctl_fioclex(&master)?;
        master
    };
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = ptsname(&master, Vec::new())?;
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    tcsetwinsize(&master, winsize(cols, rows))?;

    let mut command = Command::new(program);
    command
        .args(args)
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .kill_on_drop(true);
    // SAFETY: the closure runs in the child between fork and exec, where only async-signal-safe
    // calls are allowed. It makes two system calls (setsid, ioctl) through rustix, allocates
    // nothing and takes no locks.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
    let child = command.spawn()?;
    // `command` (and with it the parent's copies of the slave) is dropped here, so the child is
    // the terminal's only user and reads end once it exits.
    drop(command);

    rustix::io::ioctl_fionbio(&master, true)?;
    // SAFETY: `master` is an `OwnedFd` moved into the `AsyncFd`: it stays open, and `as_raw_fd`
    // returns the same descriptor, until the `AsyncFd` is dropped (nothing calls `into_inner`).
    #[allow(unsafe_code)]
    let master =
        unsafe { AsyncFd::register_with_interest(master, Interest::READABLE | Interest::WRITABLE) }
            .map_err(|e| e.into_parts().1)?;
    Ok((Pty { master }, child))
}

fn winsize(cols: u16, rows: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Pty {
    /// Reads what the child wrote. `Ok(0)` once the child side is closed (Linux reports that as
    /// `EIO`, which is mapped to `Ok(0)` here).
    pub(crate) async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.master.readable().await?;
            match guard
                .try_io(|fd| rustix::io::read(fd.get_ref(), &mut *buf).map_err(io::Error::from))
            {
                Ok(Ok(n)) => return Ok(n),
                Ok(Err(e)) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                    return Ok(0);
                }
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
    }

    /// Writes all of `data` to the child's input.
    pub(crate) async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut guard = self.master.writable().await?;
            match guard.try_io(|fd| rustix::io::write(fd.get_ref(), data).map_err(io::Error::from))
            {
                Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(Ok(n)) => data = &data[n..],
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
        Ok(())
    }

    /// Tells the child the terminal's new size (it receives `SIGWINCH`).
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        tcsetwinsize(self.master.get_ref().as_fd(), winsize(cols, rows))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    fn sh(script: &str) -> Launch {
        Launch {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![("KELPIE_TEST".into(), "yes".into())],
        }
    }

    async fn read_to_end(pty: &Pty) -> String {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        timeout(Duration::from_secs(10), async {
            loop {
                let n = pty.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("terminal did not close");
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn child_gets_a_controlling_terminal_size_and_environment() {
        let (pty, mut child) = spawn(
            &sh("test -t 0 && test -t 1 && echo tty; stty size; echo $KELPIE_TEST"),
            100,
            30,
        )
        .unwrap();
        let out = read_to_end(&pty).await;
        assert!(out.contains("tty"), "{out:?}");
        assert!(out.contains("30 100"), "{out:?}");
        assert!(out.contains("yes"), "{out:?}");
        assert!(child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn input_reaches_the_child_and_resizes_are_seen() {
        let (pty, mut child) = spawn(&sh("read line; echo got:$line; stty size"), 80, 24).unwrap();
        pty.resize(132, 50).unwrap();
        pty.write_all(b"hello\r").await.unwrap();
        let out = read_to_end(&pty).await;
        assert!(out.contains("got:hello"), "{out:?}");
        assert!(out.contains("50 132"), "{out:?}");
        assert!(child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn closing_the_terminal_hangs_up_the_child() {
        let (pty, mut child) = spawn(&sh("sleep 30"), 80, 24).unwrap();
        drop(pty);
        let status = timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("child outlived its terminal")
            .unwrap();
        assert!(!status.success());
    }

    #[tokio::test]
    async fn missing_programs_and_empty_commands_fail_to_start() {
        let missing = Launch {
            argv: vec!["/nonexistent/kelpie-test".into()],
            env: vec![],
        };
        assert_eq!(
            spawn(&missing, 80, 24).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let empty = Launch {
            argv: vec![],
            env: vec![],
        };
        assert!(spawn(&empty, 80, 24).is_err());
    }
}
