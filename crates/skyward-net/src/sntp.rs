//! Asking a network time server for the time, as SNTP simple clients do:
//! one datagram out, one back, and the server's send time is the answer.

use anyhow::{bail, Context, Result};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Duration;

const PORT: u16 = 123;

/// How long a server gets to answer.
const WAIT: Duration = Duration::from_secs(3);

/// Seconds from 1900-01-01, where a network time is counted, to 1970-01-01,
/// where Unix time is.
const EPOCH: u64 = 2_208_988_800;

/// The datagram a client sends: no leap warning, version 4, mode 3 (client),
/// and no other field set — the server answers with its own send time.
pub fn question() -> [u8; 48] {
    let mut packet = [0u8; 48];
    packet[0] = 0x23;
    packet
}

/// The time `packet` carries, as Unix milliseconds, from the stamp the
/// server put on its answer as it sent it. A packet that is not an answer
/// of a time server's own gives none.
pub fn answered(packet: &[u8]) -> Result<u64> {
    let head = packet.first().copied().context("the time server's answer is empty")?;
    if head & 0x7 != 4 {
        bail!("the time server answered in mode {}", head & 0x7);
    }
    if packet.len() < 48 {
        bail!("the time server's answer is {} bytes", packet.len());
    }
    if packet[1] == 0 {
        bail!("the time server turns askers away");
    }
    // The send stamp is the last 8 bytes: seconds since 1900, then a
    // fraction of a second.
    let seconds = u32::from_be_bytes([packet[40], packet[41], packet[42], packet[43]]) as u64;
    let fraction = u32::from_be_bytes([packet[44], packet[45], packet[46], packet[47]]);
    if seconds < EPOCH {
        bail!("the time server's time is before 1970");
    }
    let unix_s = seconds - EPOCH;
    Ok(unix_s * 1000 + ((fraction as u64 * 1000) >> 32))
}

/// Ask `server` for the time and give it as Unix milliseconds.
pub fn time(server: Ipv4Addr) -> Result<u64> {
    let socket = UdpSocket::bind("0.0.0.0:0").context("make a time socket")?;
    socket.set_read_timeout(Some(WAIT)).context("time the time server's answer")?;
    socket.send_to(&question(), SocketAddrV4::new(server, PORT)).with_context(|| format!("ask {server}"))?;
    let mut packet = [0u8; 48];
    let (n, _) = socket.recv_from(&mut packet).with_context(|| format!("wait for {server}"))?;
    answered(&packet[..n])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_is_a_client_asking_with_nothing_set() {
        let q = question();
        assert_eq!(q[0], 0x23, "no leap warning, version 4, mode 3");
        assert!(q[1..].iter().all(|&b| b == 0));
    }

    #[test]
    fn an_answer_carries_the_time_the_server_sent_it() {
        // 2026-06-01 00:00:00 UTC is 1780272000 as Unix time, and
        // 3989260800 as seconds from 1900.
        let mut packet = [0u8; 48];
        packet[0] = 0x24;
        packet[1] = 2;
        packet[40..44].copy_from_slice(&3_989_260_800u32.to_be_bytes());
        packet[44..48].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        assert_eq!(answered(&packet).unwrap(), 1_780_272_000_500, "with half a second");
    }

    #[test]
    fn a_packet_that_is_no_time_server_answer_is_refused() {
        let mut q = question();
        assert!(answered(&q).is_err(), "a client's own question is not an answer");
        q[0] = 0x24;
        q[1] = 0;
        assert!(answered(&q).is_err(), "a kiss of death");
        q[1] = 1;
        q[40..44].copy_from_slice(&100u32.to_be_bytes());
        assert!(answered(&q).is_err(), "a time before 1970");
        assert!(answered(&[]).is_err());
    }
}
