//! Lets a game without network reach the Steam client, and nothing else.
//!
//! Games talk to Steam over a port of this computer, which a sandbox without
//! network doesn't have. So before the game starts, `connect` opens the same
//! port inside, and hands it out through a socket file. A port keeps belonging
//! to the network it was opened in, so `Relay` can then take the game's
//! connections from outside, and nothing has to keep running inside.

use anyhow::{Context, Result, bail};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use std::ffi::OsString;
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where Steam listens for games.
const PORT: u16 = 57343;

/// The outer end. Ends with the program that started it.
pub struct Relay {
    socket: PathBuf,
}

impl Relay {
    /// Wait in the background for the game's port to come through `socket`.
    pub fn start(socket: &Path) -> Result<Self> {
        Self::start_to(socket, PORT)
    }

    fn start_to(socket: &Path, port: u16) -> Result<Self> {
        if let Some(folder) = socket.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // From a process that had the same ID.
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket)
            .with_context(|| format!("cannot create {}", socket.display()))?;
        std::thread::spawn(move || {
            if let Err(e) = serve(listener, port) {
                eprintln!("the game can't reach Steam: {e:#}");
            }
        });
        Ok(Self {
            socket: socket.into(),
        })
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn serve(listener: UnixListener, port: u16) -> Result<()> {
    // Only once: `connect` comes before the game, which gets no say in this.
    let (stream, _) = listener.accept()?;
    drop(listener);
    let inside = receive(&stream)?;
    drop(stream);
    for game in inside.incoming() {
        let game = game?;
        // If Steam is gone, the game sees its connection end.
        match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
            Ok(steam) => join(game, steam)?,
            Err(e) => eprintln!("cannot reach Steam: {e}"),
        }
    }
    Ok(())
}

/// Copy everything between two connections, in both directions.
fn join(a: TcpStream, b: TcpStream) -> Result<()> {
    // The messages are small, and the game waits for each answer.
    a.set_nodelay(true)?;
    b.set_nodelay(true)?;
    for (from, to) in [(a.try_clone()?, b.try_clone()?), (b, a)] {
        std::thread::spawn(move || copy(from, to));
    }
    Ok(())
}

fn copy(mut from: TcpStream, mut to: TcpStream) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(count @ 1..) = from.read(&mut buffer) {
        if to.write_all(&buffer[..count]).is_err() {
            // Nobody listens anymore, so the sender should stop, too.
            let _ = from.shutdown(Shutdown::Both);
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// The inner end: open Steam's port, hand it out and become `command`. Only
/// returns if that fails.
pub fn connect(socket: &Path, command: &[OsString]) -> Result<()> {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))
        .context("cannot open Steam's port in the sandbox")?;
    send(&UnixStream::connect(socket)?, &port)?;
    drop(port);
    let (program, args) = command.split_first().context("no command")?;
    let error = Command::new(program).args(args).exec();
    Err(error).with_context(|| format!("cannot start {}", program.display()))
}

fn send(stream: &UnixStream, port: &TcpListener) -> Result<()> {
    let ports = [port.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut extra = SendAncillaryBuffer::new(&mut space);
    if !extra.push(SendAncillaryMessage::ScmRights(&ports)) {
        bail!("no space for the port");
    }
    sendmsg(
        stream,
        &[IoSlice::new(b"p")],
        &mut extra,
        SendFlags::empty(),
    )?;
    Ok(())
}

fn receive(stream: &UnixStream) -> Result<TcpListener> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut extra = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    let mut data = [IoSliceMut::new(&mut byte)];
    recvmsg(stream, &mut data, &mut extra, RecvFlags::CMSG_CLOEXEC)?;
    let mut ports = extra.drain().filter_map(|message| match message {
        RecvAncillaryMessage::ScmRights(ports) => Some(ports),
        _ => None,
    });
    let port = ports.next().and_then(|mut ports| ports.next());
    Ok(port.context("the sandbox ended early")?.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connects_the_game_with_steam() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("folder/socket");
        let steam = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = steam.local_addr().unwrap().port();
        let relay = Relay::start_to(&socket, port).unwrap();

        let inside = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = inside.local_addr().unwrap();
        send(&UnixStream::connect(&socket).unwrap(), &inside).unwrap();
        drop(inside);

        // More than one at a time, and more than fits into one message.
        let question = vec![7; 300_000];
        for _ in 0..2 {
            let mut game = TcpStream::connect(address).unwrap();
            let (mut client, _) = steam.accept().unwrap();
            let sent = question.clone();
            let sender = std::thread::spawn(move || {
                game.write_all(&sent).unwrap();
                game.shutdown(Shutdown::Write).unwrap();
                let mut answer = String::new();
                game.read_to_string(&mut answer).unwrap();
                answer
            });
            let mut received = Vec::new();
            client.read_to_end(&mut received).unwrap();
            assert!(received == question);
            client.write_all(b"yes").unwrap();
            drop(client);
            assert_eq!(sender.join().unwrap(), "yes");
        }
        drop(relay);
        assert!(!socket.exists());
    }
}
