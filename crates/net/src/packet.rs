//! Taking packets apart and putting them together. Everything is big-endian.

use crate::MacAddress;

pub const ETHERNET_HEADER: usize = 14;
pub const IP_HEADER: usize = 20;
const UDP_HEADER: usize = 8;

pub const TYPE_IP: u16 = 0x0800;
pub const TYPE_ARP: u16 = 0x0806;

pub const ICMP: u8 = 1;
pub const TCP: u8 = 6;
pub const UDP: u8 = 17;

pub type Ip = [u8; 4];

pub fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u16::from_be_bytes(*bytes))
}

pub fn array_at<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..)?.first_chunk().copied()
}

/// The checksum of the internet protocols (RFC 1071). Over data that include
/// their correct checksum it is 0.
pub fn checksum<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> u16 {
    // Every part but the last has an even length.
    let words = parts.into_iter().flat_map(|part| part.chunks(2));
    let sum: u64 = words
        .map(|word| u64::from(word[0]) << 8 | u64::from(*word.get(1).unwrap_or(&0)))
        .sum();
    let mut sum = sum;
    while sum > 0xffff {
        sum = (sum >> 16) + (sum & 0xffff);
    }
    !(sum as u16)
}

pub struct Ethernet<'a> {
    pub to: MacAddress,
    pub from: MacAddress,
    pub kind: u16,
    pub data: &'a [u8],
}

impl<'a> Ethernet<'a> {
    pub fn parse(frame: &'a [u8]) -> Option<Self> {
        Some(Self {
            to: array_at(frame, 0)?,
            from: array_at(frame, 6)?,
            kind: u16_at(frame, 12)?,
            data: &frame[ETHERNET_HEADER..],
        })
    }

    pub fn build(&self) -> Vec<u8> {
        [
            &self.to,
            &self.from,
            &self.kind.to_be_bytes()[..],
            self.data,
        ]
        .concat()
    }
}

/// A packet of version 4 of the Internet Protocol (RFC 791)
pub struct Ipv4<'a> {
    pub from: Ip,
    pub to: Ip,
    pub protocol: u8,
    pub data: &'a [u8],
}

impl<'a> Ipv4<'a> {
    /// Fragments are refused too.
    pub fn parse(packet: &'a [u8]) -> Option<Self> {
        const FRAGMENT: u16 = 0x3fff;
        let first = *packet.first()?;
        let header = usize::from(first & 15) * 4;
        let length = usize::from(u16_at(packet, 2)?);
        if first >> 4 != 4 || header < IP_HEADER || length < header {
            return None;
        }
        // Short frames are padded.
        let packet = packet.get(..length)?;
        if checksum([&packet[..header]]) != 0 || u16_at(packet, 6)? & FRAGMENT != 0 {
            return None;
        }
        Some(Self {
            from: array_at(packet, 12)?,
            to: array_at(packet, 16)?,
            protocol: packet[9],
            data: &packet[header..],
        })
    }

    pub fn build(&self) -> Vec<u8> {
        const TIME_TO_LIVE: u8 = 64;
        let length = (IP_HEADER + self.data.len()) as u16;
        let mut packet = vec![0x45, 0];
        packet.extend(length.to_be_bytes());
        packet.extend([0, 0, 0, 0, TIME_TO_LIVE, self.protocol, 0, 0]);
        packet.extend(self.from);
        packet.extend(self.to);
        let sum = checksum([&packet[..]]);
        packet[10..12].copy_from_slice(&sum.to_be_bytes());
        packet.extend(self.data);
        packet
    }

    /// Whether the checksum of a TCP segment is correct (RFC 9293)
    pub fn is_intact_tcp(&self) -> bool {
        checksum([&self.pseudo_header(self.data.len())[..], self.data]) == 0
    }

    /// What the checksums of UDP (RFC 768) and TCP cover besides the data
    pub fn pseudo_header(&self, length: usize) -> [u8; 12] {
        let mut header = [0; 12];
        header[..4].copy_from_slice(&self.from);
        header[4..8].copy_from_slice(&self.to);
        header[9] = self.protocol;
        header[10..].copy_from_slice(&(length as u16).to_be_bytes());
        header
    }
}

pub struct Udp<'a> {
    pub from: u16,
    pub to: u16,
    pub data: &'a [u8],
}

impl<'a> Udp<'a> {
    pub fn parse(packet: &Ipv4<'a>) -> Option<Self> {
        let length = usize::from(u16_at(packet.data, 4)?);
        let datagram = packet.data.get(..length)?;
        let data = datagram.get(UDP_HEADER..)?;
        let sum = checksum([&packet.pseudo_header(length)[..], datagram]);
        // The sender may leave it out.
        if u16_at(datagram, 6)? != 0 && sum != 0 {
            return None;
        }
        Some(Self {
            from: u16_at(datagram, 0)?,
            to: u16_at(datagram, 2)?,
            data,
        })
    }

    /// Returns the whole IP packet.
    pub fn build(&self, from: Ip, to: Ip) -> Vec<u8> {
        let length = UDP_HEADER + self.data.len();
        let mut datagram = Vec::with_capacity(length);
        for value in [self.from, self.to, length as u16, 0] {
            datagram.extend(value.to_be_bytes());
        }
        datagram.extend(self.data);
        let mut packet = Ipv4 {
            from,
            to,
            protocol: UDP,
            data: &[],
        };
        let sum = checksum([&packet.pseudo_header(length)[..], &datagram]);
        // Zero would mean that there is none.
        let sum = if sum == 0 { 0xffff } else { sum };
        datagram[6..8].copy_from_slice(&sum.to_be_bytes());
        packet.data = &datagram;
        packet.build()
    }
}
