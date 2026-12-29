//! Finds the addresses of names with the resolver of the host.

use crate::{gateway::Question, outside::is_public, packet::Ip};
use std::{
    net::{IpAddr, ToSocketAddrs},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
};

/// Every one has a thread, because the resolver waits for its answer.
const MAX_ASKED: usize = 16;
/// As many as always fit into an answer
const MAX_ADDRESSES: usize = 8;

pub struct Names {
    asked: Vec<(u64, Question)>,
    /// Number of the last question
    number: u64,
    sender: Sender<(u64, Vec<IpAddr>)>,
    results: Receiver<(u64, Vec<IpAddr>)>,
    lookup: fn(&str) -> Vec<IpAddr>,
}

impl Names {
    pub fn new() -> Self {
        Self::with(|name| {
            let found = (name, 0).to_socket_addrs();
            found.map_or(vec![], |found| found.map(|address| address.ip()).collect())
        })
    }

    pub fn with(lookup: fn(&str) -> Vec<IpAddr>) -> Self {
        let (sender, results) = channel();
        Self {
            asked: vec![],
            number: 0,
            sender,
            results,
            lookup,
        }
    }

    /// Returns the frame with the answer if it needs no search. Otherwise `next`
    /// returns it later.
    pub fn ask(&mut self, question: Question) -> Option<Vec<u8>> {
        // Of what is asked for besides, the guest can use nothing.
        let Some(name) = question.name() else {
            return Some(question.answer(&[]));
        };
        // Whoever gets no answer asks again.
        if self.asked.len() >= MAX_ASKED || self.asked.iter().any(|(_, asked)| *asked == question) {
            return None;
        }
        self.number += 1;
        let (number, sender, lookup) = (self.number, self.sender.clone(), self.lookup);
        let search = move || _ = sender.send((number, lookup(&name)));
        let thread = thread::Builder::new().name("vblub-name".into());
        if thread.spawn(search).is_ok() {
            self.asked.push((number, question));
        }
        None
    }

    /// Whoever asked is not there any more.
    pub fn forget(&mut self) {
        self.asked.clear();
    }

    pub fn is_idle(&self) -> bool {
        self.asked.is_empty()
    }

    /// The frame with the next answer that was found
    pub fn next(&mut self) -> Option<Vec<u8>> {
        let (at, addresses) = loop {
            let (number, addresses) = self.results.try_recv().ok()?;
            if let Some(at) = self.asked.iter().position(|(asked, _)| *asked == number) {
                break (at, addresses);
            }
        };
        let (_, question) = self.asked.swap_remove(at);
        let mut allowed: Vec<Ip> = vec![];
        for address in addresses {
            if let IpAddr::V4(ip) = address
                && is_public(address)
                && !allowed.contains(&ip.octets())
                && allowed.len() < MAX_ADDRESSES
            {
                allowed.push(ip.octets());
            }
        }
        // The guest does not learn which names there are inside.
        Some(if allowed.is_empty() {
            question.unknown()
        } else {
            question.answer(&allowed)
        })
    }
}
