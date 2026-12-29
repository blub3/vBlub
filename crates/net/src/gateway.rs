//! The gateway of the guest's network, which is there whatever is behind it.

use crate::{
    MacAddress,
    packet::{Ethernet, ICMP, Ip, Ipv4, TYPE_ARP, TYPE_IP, UDP, Udp, array_at, checksum, u16_at},
};

/// Locally administered: no maker has it.
pub const GATEWAY_MAC: MacAddress = *b"\x02vBlub";
const BROADCAST_MAC: MacAddress = [0xff; 6];
pub const GATEWAY: Ip = [10, 0, 2, 2];
pub const GUEST: Ip = [10, 0, 2, 15];
const NETMASK: Ip = [255, 255, 255, 0];
const EVERYBODY: Ip = [255; 4];
const NOBODY: Ip = [0; 4];

const DHCP_SERVER: u16 = 67;
const DHCP_CLIENT: u16 = 68;
const DNS: u16 = 53;

/// The addresses of a network that a guest sees
#[derive(Clone)]
pub struct Side {
    pub gateway: Ip,
    pub guest: Ip,
    /// Whether the guest shall ask the gateway for the way out
    pub is_router: bool,
    /// Whom it shall ask for names. The gateway answers for all of them.
    pub name_servers: Vec<Ip>,
}

impl Side {
    fn is_everybody(&self, address: Ip) -> bool {
        let [a, b, c, _] = self.gateway;
        [EVERYBODY, [a, b, c, 255]].contains(&address)
    }

    /// Whether the gateway answers at this address
    fn is_gateway(&self, address: Ip) -> bool {
        address == self.gateway || self.name_servers.contains(&address)
    }
}

/// What the gateway makes of a frame
pub enum Reply<'a> {
    /// The frame that answers it
    Frame(Vec<u8>),
    Question(Question),
    /// Meant for somebody behind the gateway
    Outward(Outward<'a>),
}

pub struct Outward<'a> {
    /// The whole packet
    pub bytes: &'a [u8],
    pub packet: Ipv4<'a>,
}

/// Finds out what `frame` wants. None if it makes no sense or has no answer.
/// No answer is longer than what a frame can hold: it repeats at most what was
/// sent, or is of a fixed size.
pub fn answer<'a>(frame: &'a [u8], side: &Side) -> Option<Reply<'a>> {
    let frame = Ethernet::parse(frame)?;
    // Answers must not go to a group.
    if ![GATEWAY_MAC, BROADCAST_MAC].contains(&frame.to) || frame.from[0] & 1 != 0 {
        return None;
    }
    let data = match frame.kind {
        TYPE_ARP => answer_arp(frame.data, side)?,
        TYPE_IP => return answer_ip(&frame, side),
        _ => return None,
    };
    Some(Reply::Frame(to_guest(frame.from, TYPE_ARP, &data)))
}

/// Whether a frame looks for some server that gives addresses
pub fn is_for_dhcp_server(frame: &Ethernet) -> bool {
    let packet = (frame.kind == TYPE_IP).then(|| Ipv4::parse(frame.data));
    let packet = packet.flatten().filter(|packet| packet.protocol == UDP);
    let datagram = packet.as_ref().and_then(Udp::parse);
    datagram.is_some_and(|datagram| datagram.to == DHCP_SERVER)
}

/// The card that a frame comes from, if its sender uses the guest's address
pub fn guest_card(frame: &[u8], guest: Ip) -> Option<MacAddress> {
    let frame = Ethernet::parse(frame)?;
    // Where the sender's IP address is
    let at = match frame.kind {
        TYPE_ARP => 14,
        TYPE_IP => 12,
        _ => return None,
    };
    let is_guest = array_at(frame.data, at)? == guest && frame.from[0] & 1 == 0;
    is_guest.then_some(frame.from)
}

/// The frame that asks for the guest's card
pub fn find_guest(side: &Side) -> Vec<u8> {
    const REQUEST: [u8; 8] = [0, 1, 8, 0, 6, 4, 0, 1];
    let unknown = [0; 6];
    let request = [
        &REQUEST[..],
        &GATEWAY_MAC,
        &side.gateway,
        &unknown,
        &side.guest,
    ]
    .concat();
    to_guest(BROADCAST_MAC, TYPE_ARP, &request)
}

/// A frame from the gateway
pub fn to_guest(guest: MacAddress, kind: u16, data: &[u8]) -> Vec<u8> {
    let frame = Ethernet {
        to: guest,
        from: GATEWAY_MAC,
        kind,
        data,
    };
    frame.build()
}

/// The Address Resolution Protocol (RFC 826) finds the hardware address of
/// somebody whose IP address is known.
fn answer_arp(request: &[u8], side: &Side) -> Option<Vec<u8>> {
    // Ethernet, IP, the lengths of their addresses, and the kind of message
    const REQUEST: [u8; 8] = [0, 1, 8, 0, 6, 4, 0, 1];
    const REPLY: [u8; 8] = [0, 1, 8, 0, 6, 4, 0, 2];
    let sender: [u8; 10] = array_at(request, 8)?;
    let wanted: Ip = array_at(request, 24)?;
    if array_at(request, 0)? != REQUEST || !side.is_gateway(wanted) {
        return None;
    }
    Some([&REPLY[..], &GATEWAY_MAC, &wanted, &sender].concat())
}

fn answer_ip<'a>(frame: &Ethernet<'a>, side: &Side) -> Option<Reply<'a>> {
    let guest = frame.from;
    let packet = Ipv4::parse(frame.data)?;
    if packet.protocol == UDP {
        let datagram = Udp::parse(&packet)?;
        let for_all = side.is_everybody(packet.to);
        match datagram.to {
            DHCP_SERVER if for_all || packet.to == side.gateway => {
                let answer = answer_dhcp(datagram.data, side)?;
                return Some(Reply::Frame(to_guest(guest, TYPE_IP, &answer)));
            }
            DNS if side.name_servers.contains(&packet.to) => {
                return Question::parse(guest, &packet, &datagram);
            }
            _ => {}
        }
    }
    if packet.protocol == ICMP && side.is_gateway(packet.to) {
        let answer = Ipv4 {
            from: packet.to,
            to: packet.from,
            protocol: ICMP,
            data: &answer_ping(packet.data)?,
        };
        return Some(Reply::Frame(to_guest(guest, TYPE_IP, &answer.build())));
    }
    (frame.to == GATEWAY_MAC && packet.from == side.guest).then_some(Reply::Outward(Outward {
        bytes: frame.data,
        packet,
    }))
}

/// RFC 792, "Echo or Echo Reply Message"
fn answer_ping(message: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 8;
    const REQUEST: [u8; 2] = [8, 0];
    if message.len() < HEADER || message[..2] != REQUEST || checksum([message]) != 0 {
        return None;
    }
    let mut reply = message.to_vec();
    reply[..4].fill(0);
    let sum = checksum([&reply[..]]);
    reply[2..4].copy_from_slice(&sum.to_be_bytes());
    Some(reply)
}

/// Somebody asks the Domain Name System (RFC 1035, section 4.1) for something
/// about a name.
#[derive(PartialEq, Eq)]
pub struct Question {
    guest: MacAddress,
    ip: Ip,
    /// Who was asked
    server: Ip,
    port: u16,
    id: [u8; 2],
    flags: u16,
    /// A name, its type and class
    question: Vec<u8>,
}

impl Question {
    /// Returns the question or, if there is something wrong with it, the frame
    /// that says so.
    fn parse<'a>(guest: MacAddress, packet: &Ipv4, datagram: &Udp) -> Option<Reply<'a>> {
        const HEADER: usize = 12;
        const IS_ANSWER: u16 = 1 << 15;
        const OPERATION: u16 = 15 << 11;
        const RECURSION_DESIRED: u16 = 1 << 8;
        const FORMAT_ERROR: u16 = 1;
        const NOT_IMPLEMENTED: u16 = 4;

        let query = datagram.data;
        let header: [u8; HEADER] = array_at(query, 0)?;
        let flags = u16_at(&header, 2)?;
        if flags & IS_ANSWER != 0 {
            return None;
        }
        let text = question(&query[HEADER..]).filter(|_| u16_at(&header, 4) == Some(1));
        let mut question = Self {
            guest,
            ip: packet.from,
            server: packet.to,
            port: datagram.from,
            id: [header[0], header[1]],
            flags: IS_ANSWER | flags & (OPERATION | RECURSION_DESIRED),
            question: vec![],
        };
        if flags & OPERATION != 0 {
            return Some(Reply::Frame(question.reply(NOT_IMPLEMENTED, &[])));
        }
        let Some(text) = text else {
            return Some(Reply::Frame(question.reply(FORMAT_ERROR, &[])));
        };
        question.question = text.to_vec();
        Some(Reply::Question(question))
    }

    /// The name, if the question is for its addresses of version 4 and it has
    /// only signs that names of computers have
    pub fn name(&self) -> Option<String> {
        const ADDRESS_INTERNET: [u8; 4] = [0, 1, 0, 1];
        let mut labels = self.question.strip_suffix(&ADDRESS_INTERNET)?;
        let mut name = String::new();
        while let [length, rest @ ..] = labels
            && *length != 0
        {
            let (label, rest) = rest.split_at_checked((*length).into())?;
            for &sign in label {
                if !sign.is_ascii_alphanumeric() && !b"-_".contains(&sign) {
                    return None;
                }
                name.push(sign.into());
            }
            name.push('.');
            labels = rest;
        }
        (!name.is_empty()).then_some(name)
    }

    /// The frame that says that there is no such name
    pub fn unknown(&self) -> Vec<u8> {
        const NAME_ERROR: u16 = 3;
        self.reply(NAME_ERROR, &[])
    }

    /// The frame that gives these addresses. If there are none, it says that
    /// the name has nothing of the kind that was asked for.
    pub fn answer(&self, addresses: &[Ip]) -> Vec<u8> {
        self.reply(0, addresses)
    }

    fn reply(&self, result: u16, addresses: &[Ip]) -> Vec<u8> {
        const RECURSION_AVAILABLE: u16 = 1 << 7;
        /// The name of the question; type and class of an address; valid for a
        /// minute; its length
        const RECORD: [u8; 12] = [0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4];
        let flags = self.flags | RECURSION_AVAILABLE | result;
        let mut answer = self.id.to_vec();
        answer.extend(flags.to_be_bytes());
        // Number of questions, then of three kinds of records
        let has_question = u8::from(!self.question.is_empty());
        answer.extend([0, has_question, 0, addresses.len() as u8, 0, 0, 0, 0]);
        answer.extend(&self.question);
        for address in addresses {
            answer.extend(RECORD);
            answer.extend(address);
        }
        let datagram = Udp {
            from: DNS,
            to: self.port,
            data: &answer,
        };
        to_guest(self.guest, TYPE_IP, &datagram.build(self.server, self.ip))
    }
}

/// The first question in `data`: a name, its type and class
fn question(data: &[u8]) -> Option<&[u8]> {
    const MAX_LABEL: u8 = 63;
    const MAX_NAME: usize = 255;
    let mut at = 0;
    loop {
        let length = *data.get(at)?;
        at += 1 + usize::from(length);
        if length > MAX_LABEL || at > MAX_NAME {
            return None;
        }
        if length == 0 {
            return data.get(..at + 4);
        }
    }
}

/// The Dynamic Host Configuration Protocol (RFC 2131, options in RFC 2132)
/// tells the guest its own address. There is only one to give away, so nothing
/// has to be remembered. Returns an IP packet.
fn answer_dhcp(request: &[u8], side: &Side) -> Option<Vec<u8>> {
    /// To a server; Ethernet; length of its addresses
    const REQUEST: [u8; 3] = [1, 1, 6];
    const REPLY: [u8; 4] = [2, 1, 6, 0];
    const BROADCAST: u16 = 1 << 15;
    const OPTIONS: usize = 240;
    const COOKIE: [u8; 4] = [99, 130, 83, 99];
    /// Older clients want at least this much.
    const MIN_BYTES: usize = 300;

    // Options
    const MASK: u8 = 1;
    const ROUTER: u8 = 3;
    const NAME_SERVER: u8 = 6;
    const WANTED_ADDRESS: u8 = 50;
    const LEASE_SECONDS: u8 = 51;
    const KIND: u8 = 53;
    const SERVER: u8 = 54;
    const END: u8 = 255;

    const DISCOVER: u8 = 1;
    const OFFER: u8 = 2;
    const WANT: u8 = 3;
    const ACCEPT: u8 = 5;
    const REFUSE: u8 = 6;
    const INFORM: u8 = 8;

    let options = request.get(OPTIONS..)?;
    if request[..3] != REQUEST || array_at(request, OPTIONS - 4)? != COOKIE {
        return None;
    }
    let option = |wanted| find_option(options, wanted);
    let address = |wanted| option(wanted).and_then(|value| <Ip>::try_from(value).ok());
    let own: Ip = array_at(request, 12)?;
    let &[kind] = option(KIND)? else {
        return None;
    };
    let kind = match kind {
        DISCOVER => OFFER,
        INFORM => ACCEPT,
        // Of another server
        WANT if address(SERVER).is_some_and(|server| server != side.gateway) => return None,
        WANT if address(WANTED_ADDRESS).unwrap_or(own) == side.guest => ACCEPT,
        WANT => REFUSE,
        _ => return None,
    };
    let is_inform = option(KIND) == Some(&[INFORM]);
    let given = if kind == REFUSE || is_inform {
        NOBODY
    } else {
        side.guest
    };

    let mut reply = REPLY.to_vec();
    reply.extend(&request[4..8]); // number of the exchange
    reply.extend([0, 0]);
    reply.extend(&request[10..12]); // flags
    reply.extend(if kind == REFUSE { NOBODY } else { own });
    reply.extend(given);
    reply.extend([0; 4]); // no server to start from
    reply.extend(&request[24..44]); // relay and hardware address
    reply.resize(OPTIONS - 4, 0);
    reply.extend(COOKIE);
    let mut add = |option, value: &[u8]| {
        reply.extend([option, value.len() as u8]);
        reply.extend(value);
    };
    add(KIND, &[kind]);
    add(SERVER, &side.gateway);
    if kind != REFUSE {
        if !is_inform {
            add(LEASE_SECONDS, &86400u32.to_be_bytes());
        }
        add(MASK, &NETMASK);
        if side.is_router {
            add(ROUTER, &side.gateway);
        }
        if !side.name_servers.is_empty() {
            add(NAME_SERVER, &side.name_servers.concat());
        }
    }
    reply.push(END);
    reply.resize(reply.len().max(MIN_BYTES), 0);

    let wants_broadcast = u16_at(request, 10)? & BROADCAST != 0;
    let to = if kind == REFUSE {
        EVERYBODY
    } else if own != NOBODY {
        own
    } else if wants_broadcast {
        EVERYBODY
    } else {
        given
    };
    let reply = Udp {
        from: DHCP_SERVER,
        to: DHCP_CLIENT,
        data: &reply,
    };
    Some(reply.build(side.gateway, to))
}

fn find_option(mut options: &[u8], wanted: u8) -> Option<&[u8]> {
    const PADDING: u8 = 0;
    const END: u8 = 255;
    loop {
        match *options {
            [PADDING, ref rest @ ..] => options = rest,
            [END, ..] => return None,
            [option, length, ref rest @ ..] => {
                let (value, rest) = rest.split_at_checked(length.into())?;
                if option == wanted {
                    return Some(value);
                }
                options = rest;
            }
            _ => return None,
        }
    }
}
