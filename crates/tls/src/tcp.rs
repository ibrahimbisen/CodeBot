//! TCP connections to a host with more than one address. An address that gives no answer (often IPv6 on a network that
//! does not carry it) does not hold up the next one (RFC 8305, as `net.connect` of Node does it).

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::net::TcpStream;

const NEXT_ADDRESS_AFTER: Duration = Duration::from_millis(250);

pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    connect_any(tokio::net::lookup_host((host, port)).await?.collect()).await
}

pub async fn connect_any(addresses: Vec<SocketAddr>) -> io::Result<TcpStream> {
    first_open(in_turns(addresses), TcpStream::connect).await
}

fn in_turns(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let preferred = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let (mut same, mut other) = (Vec::new(), Vec::new());
    for address in addresses {
        if address.is_ipv6() == preferred { same.push(address) } else { other.push(address) }
    }
    let mut other = other.into_iter();
    let mut ordered: Vec<SocketAddr> = same.into_iter().flat_map(|address| [Some(address), other.next()]).flatten().collect();
    ordered.extend(other);
    ordered
}

async fn first_open<T, F>(addresses: Vec<SocketAddr>, open: impl Fn(SocketAddr) -> F) -> io::Result<T>
where
    F: Future<Output = io::Result<T>>,
{
    let mut waiting = addresses.into_iter();
    let mut running = FuturesUnordered::new();
    let mut failure = io::Error::new(io::ErrorKind::NotFound, "The host has no address.");
    loop {
        match waiting.next() {
            Some(address) => running.push(open(address)),
            None if running.is_empty() => return Err(failure),
            None => {}
        }
        tokio::select! {
            Some(opened) = running.next() => match opened {
                Ok(connection) => return Ok(connection),
                Err(error) => failure = error,
            },
            () = tokio::time::sleep(NEXT_ADDRESS_AFTER), if waiting.len() > 0 => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_two_kinds_of_addresses_take_turns() {
        let found = ["[2001:db8::1]:443", "[2001:db8::2]:443", "[2001:db8::3]:443", "192.0.2.1:443"].map(address).to_vec();
        let ordered = ["[2001:db8::1]:443", "192.0.2.1:443", "[2001:db8::2]:443", "[2001:db8::3]:443"].map(address).to_vec();
        assert_eq!(in_turns(found), ordered);
        let found = ["192.0.2.1:443", "[2001:db8::1]:443", "[2001:db8::2]:443"].map(address).to_vec();
        assert_eq!(in_turns(found.clone()), found);
        assert_eq!(in_turns(Vec::new()), Vec::new());
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_without_an_answer_does_not_hold_up_the_next_one() {
        let silent = address("[2001:db8::1]:443");
        let good = address("192.0.2.1:443");
        let open = |address: SocketAddr| async move {
            if address == silent {
                std::future::pending::<()>().await;
            }
            Ok(address)
        };
        let began = tokio::time::Instant::now();
        assert_eq!(first_open(vec![silent, good], open).await.unwrap(), good);
        assert_eq!(began.elapsed(), NEXT_ADDRESS_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_address_starts_the_next_one_at_once() {
        let refused = address("[2001:db8::1]:443");
        let good = address("192.0.2.1:443");
        let open = |address: SocketAddr| async move {
            if address == refused { Err(io::Error::from(io::ErrorKind::ConnectionRefused)) } else { Ok(address) }
        };
        let began = tokio::time::Instant::now();
        assert_eq!(first_open(vec![refused, good], open).await.unwrap(), good);
        assert_eq!(began.elapsed(), Duration::ZERO);
        assert_eq!(first_open(vec![refused], open).await.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(first_open(Vec::new(), open).await.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
