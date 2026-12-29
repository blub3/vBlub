//! What assistants asked for and is not done yet. It waits here and not at the
//! machines, where nobody could take it back: a machine gets one request of assistants
//! at a time. So the person never waits for more than that one, and whatever they
//! switch off counts for everything behind it.

use super::Asker;
use crate::{
    assistants::{Abilities, Ability, Look, Permitted, Ticket},
    client::ClientId,
};
use std::collections::{BTreeSet, VecDeque};

struct Turn {
    /// Of the host. Those that assistants choose can come twice.
    number: u64,
    client: ClientId,
    /// The one that they chose
    id: u64,
    machine: Option<String>,
    needs: Option<Ability>,
    ticket: Option<Ticket>,
    stage: Stage,
}

enum Stage {
    Waits(Box<Permitted>),
    /// Somebody looks whether it is still allowed.
    IsLookedAt,
    Runs,
    /// The same, but whoever asked may not use the machine any more.
    IsLate,
}

impl Turn {
    fn asker(&self) -> Asker {
        Asker {
            client: self.client,
            id: self.id,
            turn: Some(self.number),
        }
    }

    fn has_begun(&self) -> bool {
        matches!(self.stage, Stage::Runs | Stage::IsLate)
    }
}

/// What has to be done with the next one
pub(super) enum Next {
    /// It was decided a moment ago.
    Do(Asker, Permitted),
    /// It had to wait, so somebody has to look again.
    LookAt(u64, Permitted),
}

/// In the order in which they came
#[derive(Default)]
pub(super) struct Turns {
    all: VecDeque<Turn>,
    last: u64,
    /// The one that has not waited yet
    fresh: Option<u64>,
}

impl Turns {
    pub fn add(&mut self, client: ClientId, mut permitted: Permitted) {
        self.last += 1;
        self.fresh = Some(self.last);
        self.all.push_back(Turn {
            number: self.last,
            client,
            id: permitted.id(),
            machine: permitted.machine().map(String::from),
            needs: permitted.needs(),
            ticket: permitted.take_ticket(),
            stage: Stage::Waits(Box::new(permitted)),
        });
    }

    /// The next one that can begin: one for each machine, and one for each client, so
    /// that everything of a client happens in its order
    pub fn next(&mut self) -> Option<Next> {
        let is_waiting = |turn: &Turn| matches!(turn.stage, Stage::Waits(_));
        let mut clients = BTreeSet::new();
        let mut machines = BTreeSet::new();
        for turn in self.all.iter().filter(|turn| !is_waiting(turn)) {
            clients.insert(turn.client);
            machines.extend(turn.machine.as_ref());
        }
        let place = self.all.iter().position(|turn| {
            // Whoever comes later must not overtake the own one.
            is_waiting(turn)
                && clients.insert(turn.client)
                && !turn
                    .machine
                    .as_ref()
                    .is_some_and(|one| machines.contains(one))
        });
        let fresh = self.fresh.take();
        let turn = &mut self.all[place?];
        let is_fresh = fresh == Some(turn.number);
        let stage = if is_fresh {
            Stage::Runs
        } else {
            Stage::IsLookedAt
        };
        let Stage::Waits(permitted) = std::mem::replace(&mut turn.stage, stage) else {
            unreachable!("only those were looked for");
        };
        Some(if is_fresh {
            Next::Do(turn.asker(), *permitted)
        } else {
            Next::LookAt(turn.number, *permitted)
        })
    }

    /// Somebody has looked. None if it was taken back meanwhile
    pub fn begin(&mut self, number: u64) -> Option<Asker> {
        let turn = self.all.iter_mut().find(|turn| turn.number == number)?;
        turn.stage = Stage::Runs;
        Some(turn.asker())
    }

    pub fn end(&mut self, number: u64, is_done: bool) {
        if let Some(place) = self.all.iter().position(|turn| turn.number == number)
            && let Some(Turn {
                ticket: Some(ticket),
                ..
            }) = self.all.remove(place)
        {
            ticket.end(is_done);
        }
    }

    /// Whether what it pressed or typed has to be taken back
    pub fn is_late(&self, number: u64) -> bool {
        let is_it = |turn: &&Turn| turn.number == number;
        let turn = self.all.iter().find(is_it);
        turn.is_none_or(|turn| matches!(turn.stage, Stage::IsLate))
    }

    /// Notes what a client may still do, and returns those that must not begin any
    /// more. They are here until their [`Turns::end`].
    pub fn limit(&mut self, client: ClientId, look: &Look) -> Vec<Asker> {
        let mut over = vec![];
        for turn in self.all.iter_mut().filter(|turn| turn.client == client) {
            let may = |ability: Option<Ability>| {
                let Some(machine) = turn.machine.as_deref() else {
                    return !look.is_nothing();
                };
                let has = |all: &Abilities| ability.is_none_or(|one| all.contains(&one));
                look.at(machine).is_none_or(|now| now.is_some_and(has))
            };
            if turn.has_begun() {
                if !may(Some(Ability::Use)) {
                    turn.stage = Stage::IsLate;
                }
            } else if !may(turn.needs) {
                over.push(turn.asker());
            }
        }
        over
    }

    /// Those that have not begun
    pub fn waiting(&self) -> Vec<Asker> {
        let waiting = self.all.iter().filter(|turn| !turn.has_begun());
        waiting.map(Turn::asker).collect()
    }

    /// Nobody will hear how the last ones end.
    pub fn clear(&mut self) {
        self.all.clear();
    }
}
