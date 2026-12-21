//! `fortling-relay <port>`: connect to `port` on the sandbox's own loopback
//! (127.0.0.1, then ::1) and pipe stdin → socket and socket → stdout until both
//! directions end.
//!
//! fortling copies this binary into each sandbox that has previews and runs it with
//! `exec` once per browser connection, so previews work for servers bound to
//! loopback only, in sandboxes with no network at all, on any runtime and with
//! any image. It runs with the sandbox's own privileges and is no more trusted
//! than anything else in it.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage: fortling-relay <port>";

fn connect(port: u16) -> io::Result<TcpStream> {
    let mut last = None;
    for addr in [
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
    ] {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
            Ok(s) => return Ok(s),
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("tried at least one address"))
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let port = match (args.next().map(|p| p.parse::<u16>()), args.next()) {
        (Some(Ok(p)), None) if p > 0 => p,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let sock = match connect(port) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fortling-relay: port {port}: {e}");
            return ExitCode::from(1);
        }
    };
    let _ = sock.set_nodelay(true);
    let mut up = match sock.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fortling-relay: {e}");
            return ExitCode::from(1);
        }
    };
    // stdin → socket; on EOF, half-close so the server sees the end of input.
    let writer = std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 32 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if up.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = up.shutdown(Shutdown::Write);
    });
    // socket → stdout, flushing each chunk (streaming responses, WebSockets).
    let mut down = sock;
    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 32 * 1024];
    loop {
        match down.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stdout
                    .write_all(&buf[..n])
                    .and_then(|_| stdout.flush())
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    // The server closed: we are done even if stdin is still open.
    drop(writer);
    ExitCode::SUCCESS
}
