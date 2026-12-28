//! Pairing: the code the host shows, and what's said over [`crate::PAIR_ALPN`].

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use data_encoding::BASE32_NOPAD;
use serde::{Deserialize, Serialize};

use crate::Bytes;

/// What a pairing code starts with, so the phone can tell it from any other
/// QR code.
const TICKET_PREFIX: &str = "HELM1-";
const TICKET_VERSION: u8 = 1;

/// The longest name a computer or phone goes by.
pub const MAX_NAME: usize = 64;

/// Where the host can be reached, besides by its endpoint id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Address {
    /// The relay it's reachable through.
    pub relay: Option<String>,
    /// Its own addresses, for a direct connection.
    pub direct: Vec<SocketAddr>,
    /// It uses the public relays and can be looked up by its id. Otherwise
    /// a device keeps away from both.
    pub public: bool,
}

/// What the QR code holds: which host to dial, and a secret that proves the
/// phone saw the code.
#[derive(Clone, PartialEq, Eq)]
pub struct Ticket {
    /// The host's endpoint id.
    pub host: [u8; 32],
    /// Works once, for a few minutes.
    pub secret: [u8; 32],
    pub address: Address,
    /// The host's name, to show while pairing.
    pub name: String,
}

impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket")
            .field("name", &self.name)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketError {
    /// Not a Helm pairing code at all.
    NotATicket,
    /// Made by another version of Helm.
    Version,
    /// Cut short or mistyped.
    Damaged,
}

impl fmt::Display for TicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TicketError::NotATicket => "That isn't a Helm pairing code.",
            TicketError::Version => {
                "That pairing code is from another version of Helm. Update Helm on both."
            }
            TicketError::Damaged => "That pairing code is incomplete. Copy all of it.",
        })
    }
}

impl std::error::Error for TicketError {}

impl Ticket {
    /// The code as text: capitals and digits only, which QR codes pack
    /// tightly.
    pub fn encode(&self) -> String {
        let mut bytes = vec![TICKET_VERSION];
        bytes.extend(self.host);
        bytes.extend(self.secret);
        bytes.push(self.address.public.into());
        push_text(&mut bytes, self.address.relay.as_deref().unwrap_or(""));
        push_text(&mut bytes, &clip(&self.name, MAX_NAME));
        for address in self.address.direct.iter().take(8) {
            match address.ip() {
                IpAddr::V4(ip) => {
                    bytes.push(4);
                    bytes.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    bytes.push(6);
                    bytes.extend(ip.octets());
                }
            }
            bytes.extend(address.port().to_be_bytes());
        }
        // Catches a code that was cut short or mistyped.
        bytes.push(checksum(&bytes));
        format!("{TICKET_PREFIX}{}", BASE32_NOPAD.encode(&bytes))
    }

    /// Reads a code, scanned or pasted: spaces, line breaks and lower case
    /// are fine.
    pub fn decode(text: &str) -> Result<Self, TicketError> {
        let text: String = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let body = text
            .strip_prefix(TICKET_PREFIX)
            .ok_or(TicketError::NotATicket)?;
        let bytes = BASE32_NOPAD
            .decode(body.as_bytes())
            .map_err(|_| TicketError::Damaged)?;
        let (sum, bytes) = bytes.split_last().ok_or(TicketError::Damaged)?;
        if checksum(bytes) != *sum {
            return Err(TicketError::Damaged);
        }
        if bytes.first() != Some(&TICKET_VERSION) {
            return Err(TicketError::Version);
        }
        let mut reader = Reader(&bytes[1..]);
        Self::read(&mut reader).ok_or(TicketError::Damaged)
    }

    fn read(reader: &mut Reader<'_>) -> Option<Self> {
        let host = reader.array()?;
        let secret = reader.array()?;
        let [public] = reader.array()?;
        let relay = reader.text()?;
        let name = reader.text()?;
        let mut direct = Vec::new();
        while let Some([family]) = reader.array::<1>() {
            let ip: IpAddr = match family {
                4 => reader.array::<4>()?.into(),
                6 => reader.array::<16>()?.into(),
                _ => return None,
            };
            direct.push(SocketAddr::new(ip, u16::from_be_bytes(reader.array()?)));
        }
        Some(Self {
            host,
            secret,
            address: Address {
                relay: (!relay.is_empty()).then_some(relay),
                direct,
                public: public != 0,
            },
            name,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn text(&mut self) -> Option<String> {
        let [length] = self.array::<1>()?;
        let (head, rest) = self.0.split_at_checked(length as usize)?;
        self.0 = rest;
        String::from_utf8(head.to_vec()).ok()
    }
}

fn push_text(bytes: &mut Vec<u8>, text: &str) {
    let text = clip(text, 255);
    bytes.push(text.len() as u8);
    bytes.extend(text.as_bytes());
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0x5a, |sum: u8, byte| sum.rotate_left(1) ^ byte)
}

/// `text` cut to at most `limit` bytes, between characters.
pub fn clip(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// What a device says about itself when it pairs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// What the human calls it.
    pub name: String,
    /// The public half of its P-256 signing key (uncompressed, 65 bytes).
    pub p256: Bytes,
    /// The public half of its ML-DSA-65 signing key (1952 bytes).
    pub mldsa: Bytes,
}

/// The device's first and only message while pairing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairHello {
    pub version: u32,
    /// A [`DeviceInfo`] as JSON. The proof covers these exact bytes, so
    /// nobody can put their own keys in.
    pub device: String,
    /// Proves the device saw the pairing code.
    pub proof: Bytes,
}

/// The host's answers: `Confirm` first, then `Paired` or `Refused`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PairReply {
    /// The code was right; now the human confirms on the host.
    Confirm {
        /// Proves the host made the pairing code.
        proof: Bytes,
    },
    Paired {
        host: HostInfo,
        address: Address,
    },
    Refused {
        reason: PairRefusal,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRefusal {
    /// The code is wrong, was used already or has run out.
    Code,
    /// The human said no, or didn't answer.
    Declined,
    /// Another version of the protocol.
    Version,
}

impl PairRefusal {
    pub fn message(self) -> &'static str {
        match self {
            PairRefusal::Code => {
                "This pairing code doesn't work anymore. Show a new one in Helm and scan it."
            }
            PairRefusal::Declined => "Pairing was declined in Helm on your computer.",
            PairRefusal::Version => {
                "Helm on your computer is another version. Update Helm on both, then pair."
            }
        }
    }
}

/// The computer, as it introduces itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub helm_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        Ticket {
            host: [7; 32],
            secret: [9; 32],
            address: Address {
                relay: Some("https://relay.example./".into()),
                direct: vec![
                    "192.0.2.7:51820".parse().unwrap(),
                    "[2001:db8::7]:51821".parse().unwrap(),
                ],
                public: true,
            },
            name: "Studio".into(),
        }
    }

    #[test]
    fn a_code_reads_back() {
        let ticket = ticket();
        let code = ticket.encode();
        assert_eq!(Ticket::decode(&code), Ok(ticket.clone()));
        // Only what a QR code's compact alphanumeric mode holds.
        assert!(
            code.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
        );
        // Pasted from a message that wrapped it, in lower case.
        let (head, tail) = code.split_at(40);
        let pasted = format!(" {}\n{} ", head.to_lowercase(), tail);
        assert_eq!(Ticket::decode(&pasted), Ok(ticket));
    }

    #[test]
    fn a_code_without_addresses_reads_back() {
        let bare = Ticket {
            address: Address::default(),
            ..ticket()
        };
        assert_eq!(Ticket::decode(&bare.encode()), Ok(bare));
    }

    #[test]
    fn damaged_codes_say_so() {
        let code = ticket().encode();
        assert_eq!(
            Ticket::decode("https://example.com"),
            Err(TicketError::NotATicket)
        );
        assert_eq!(Ticket::decode(""), Err(TicketError::NotATicket));
        for cut in [TICKET_PREFIX.len(), 20, code.len() - 8] {
            assert_eq!(Ticket::decode(&code[..cut]), Err(TicketError::Damaged));
        }
        let mut wrong = code.clone().into_bytes();
        wrong[30] = if wrong[30] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            Ticket::decode(std::str::from_utf8(&wrong).unwrap()),
            Err(TicketError::Damaged)
        );
    }

    #[test]
    fn a_ticket_never_logs_its_secret() {
        let logged = format!("{:?}", ticket());
        assert!(logged.contains("Studio"));
        assert!(!logged.contains("9, 9"), "{logged}");
    }

    #[test]
    fn names_are_cut_between_characters() {
        assert_eq!(clip("héllo", 2), "h");
        assert_eq!(clip("héllo", 3), "hé");
        assert_eq!(clip("hi", 64), "hi");
    }
}
