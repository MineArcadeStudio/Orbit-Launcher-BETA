//! The launcher's end of server hosting's tunnel. It only ever connects out: one line to the relay stays open, and for
//! each member who joins the relay says `OPEN <ticket>`, which gets its own connection, joined to the server on this PC.
//! Neither side learns the other's address.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::watch;

use crate::error::{LauncherError, Result};

const CONNECT: Duration = Duration::from_secs(10);
/// The relay says PING every 15 seconds.
const SILENCE: Duration = Duration::from_secs(50);

/// Where to connect, and the one-time ticket that says which server this is.
#[derive(Debug, Clone)]
pub struct Way {
    pub host: String,
    pub port: u16,
    pub ticket: String,
}

fn is_ticket(t: &str) -> bool {
    t.len() == 48 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn dial(way: &Way) -> Result<TcpStream> {
    let s = tokio::time::timeout(CONNECT, TcpStream::connect((way.host.as_str(), way.port)))
        .await
        .map_err(|_| LauncherError::msg("The hosting server didn't answer."))??;
    s.set_nodelay(true)?;
    Ok(s)
}

/// Keeps the server reachable until `stop` is dropped or turns true. `way` asks for a fresh ticket each time; `online`
/// hears whether members can join right now.
pub async fn keep<F, Fut>(local_port: u16, mut stop: watch::Receiver<bool>, way: F, online: impl Fn(std::result::Result<(), String>) + Send)
where
    F: Fn() -> Fut + Send,
    Fut: Future<Output = Result<Way>> + Send,
{
    let mut wait = 2;
    loop {
        let once = async {
            let way = way().await?;
            let line = open(&way).await?;
            online(Ok(()));
            Ok::<_, LauncherError>((way, line))
        };
        let gone = async {
            // a dropped sender means the server is gone too
            while !*stop.borrow() && stop.changed().await.is_ok() {}
        };
        let failed = tokio::select! {
            _ = gone => return,
            r = async {
                let (way, line) = once.await?;
                serve(way, line, local_port).await
            } => r,
        };
        let (why, was_up) = match failed {
            Ok(()) => ("The connection to the hosting server was lost.".to_string(), true),
            Err(e) => (e.to_string(), false),
        };
        log::warn!("tunnel: {why}");
        online(Err(why));
        if was_up {
            wait = 2;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
            _ = async { while !*stop.borrow() && stop.changed().await.is_ok() {} } => return,
        }
        wait = (wait * 2).min(60);
    }
}

async fn open(way: &Way) -> Result<BufReader<TcpStream>> {
    if !is_ticket(&way.ticket) {
        return Err(LauncherError::msg("The hosting server's answer made no sense."));
    }
    let mut s = BufReader::new(dial(way).await?);
    s.write_all(format!("ORBIT-HOST {}\n", way.ticket).as_bytes()).await?;
    let mut line = String::new();
    tokio::time::timeout(CONNECT, s.read_line(&mut line)).await.map_err(|_| LauncherError::msg("The hosting server didn't answer."))??;
    if line.trim() != "READY" {
        return Err(LauncherError::msg("The hosting server didn't let this server online."));
    }
    Ok(s)
}

/// Answers the relay until the line ends. Dropping it ends the players' connections too.
async fn serve(way: Way, mut line: BufReader<TcpStream>, local_port: u16) -> Result<()> {
    let way = Arc::new(way);
    let mut players = tokio::task::JoinSet::new();
    loop {
        // read_until keeps what it has if it's dropped, but nothing here drops it halfway: the timeout ends the line
        let mut said = Vec::new();
        match tokio::time::timeout(SILENCE, line.read_until(b'\n', &mut said)).await {
            Ok(Ok(n)) if n > 0 && n < 200 => {}
            _ => return Ok(()),
        }
        while players.try_join_next().is_some() {}
        let said = String::from_utf8_lossy(&said);
        let said = said.trim();
        if said == "PING" {
            if line.write_all(b".").await.is_err() {
                return Ok(());
            }
        } else if let Some(ticket) = said.strip_prefix("OPEN ").filter(|t| is_ticket(t)) {
            let (way, ticket) = (way.clone(), ticket.to_string());
            players.spawn(async move {
                if let Err(e) = player(&way, &ticket, local_port).await {
                    log::warn!("tunnel: a player couldn't be connected: {e}");
                }
            });
        }
    }
}

async fn player(way: &Way, ticket: &str, local_port: u16) -> Result<()> {
    // the server first: without it the relay tells the player it didn't answer
    let mut server = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, local_port))).await?;
    server.set_nodelay(true)?;
    let mut relay = dial(way).await?;
    relay.write_all(format!("ORBIT-DATA {ticket}\n").as_bytes()).await?;
    let _ = tokio::io::copy_bidirectional_with_sizes(&mut relay, &mut server, 32 * 1024, 32 * 1024).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    const T: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    #[tokio::test]
    async fn joins_players_to_the_server_and_comes_back() {
        // the "server" says everything back
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = server.accept().await {
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = relay.local_addr().unwrap().port();
        let (stop, stopped) = watch::channel(false);
        let (say, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let kept = tokio::spawn(keep(
            local,
            stopped,
            move || async move { Ok(Way { host: "127.0.0.1".into(), port, ticket: T.into() }) },
            move |r| {
                let _ = say.send(r.is_ok());
            },
        ));

        let hello = format!("ORBIT-HOST {T}\n");
        for round in 0..2 {
            let (mut line, _) = relay.accept().await.unwrap();
            let mut b = vec![0; hello.len()];
            line.read_exact(&mut b).await.unwrap();
            assert_eq!(b, hello.as_bytes());
            line.write_all(b"READY\nPING\n").await.unwrap();
            assert_eq!(line.read_u8().await.unwrap(), b'.');
            assert_eq!(heard.recv().await, Some(true));
            line.write_all(format!("OPEN nonsense\nOPEN {T}\n").as_bytes()).await.unwrap();
            let (mut data, _) = relay.accept().await.unwrap();
            let mut b = vec![0; hello.len()];
            data.read_exact(&mut b).await.unwrap();
            assert_eq!(b, format!("ORBIT-DATA {T}\n").as_bytes());
            let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
            let (mut r, mut w) = data.split();
            let mut back = vec![0; big.len()];
            let (sent, got) = tokio::join!(w.write_all(&big), r.read_exact(&mut back));
            sent.unwrap();
            got.unwrap();
            assert!(big == back, "round {round}");
            if round == 0 {
                drop(line);
                assert_eq!(heard.recv().await, Some(false));
                // its players go with it
                assert_eq!(data.read(&mut [0; 8]).await.unwrap_or(0), 0);
            } else {
                stop.send(true).unwrap();
                tokio::time::timeout(Duration::from_secs(3), kept).await.expect("stops when told").unwrap();
                break;
            }
        }
    }
}
