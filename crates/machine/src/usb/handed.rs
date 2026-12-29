//! Devices that belong to the computer and were handed over to the machine.
//!
//! The device itself is elsewhere, behind `Remote`, and takes its time to
//! answer. So whole transfers go there instead of single packets, and until the
//! answer is here, the device is "not ready". The guest sees a device of USB
//! 1.1, whatever it really is.

use super::{Answer, Device, Plugged};
use std::{collections::BTreeMap, mem};

/// So many frames may pass before a transfer that the driver does not ask for
/// any more is taken back. Endpoints for reports are asked every 32.
const LONGEST_SILENCE: u32 = 64;
/// The largest packet of a control or bulk endpoint in USB 1.1
const LARGEST_PACKET: u16 = 64;
const DESCRIPTION_BYTES: u16 = 18;
const CONFIGURATION_HEAD: u16 = 9;

/// Kinds of descriptions (USB specification 1.1, table 9-5; 2.0 and 3.0 for
/// the others)
const DEVICE: u8 = 1;
const CONFIGURATION: u8 = 2;
const ENDPOINT: u8 = 5;
const QUALIFIER: u8 = 6;
const OTHER_SPEED: u8 = 7;
const CAPABILITIES: u8 = 15;
const COMPANION: u8 = 0x30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Speed {
    Low,
    Full,
    High,
    Super,
}

/// What the real device shall do. Every order but `Cancel` is answered once,
/// with its number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// A request on endpoint 0. The first byte of `setup` tells the direction,
    /// the last two the length.
    Request {
        setup: [u8; 8],
        data: Vec<u8>,
    },
    /// These three are requests, too, but the host has to know of them.
    Configure(u8),
    Interface {
        number: u8,
        setting: u8,
    },
    ClearHalt {
        endpoint: u8,
    },
    Send {
        endpoint: u8,
        data: Vec<u8>,
    },
    Receive {
        endpoint: u8,
        length: usize,
    },
    /// Take back the order with this number, which is answered nevertheless,
    /// with what came until then.
    Cancel(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The device refused.
    Stall,
    /// It does not answer, or the order was taken back.
    Silent,
}

impl From<Failure> for Answer {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Stall => Self::Stall,
            Failure::Silent => Self::Silent,
        }
    }
}

/// What the device sent, or nothing for orders that send something to it
pub type Reply = Result<Vec<u8>, Failure>;

/// The way to a real device. None of this may wait.
pub trait Remote: Send {
    fn order(&mut self, number: u32, order: Order);
    /// The next answer that is here
    fn reply(&mut self) -> Option<(u32, Reply)>;
}

/// The transfers of one direction of an endpoint
#[derive(Default)]
struct Flow {
    /// The number of the order that is under way
    order: Option<u32>,
    is_cancelled: bool,
    /// What is sent
    sent: Vec<u8>,
    /// What came back: data that the guest has not fetched yet, too
    reply: Option<Reply>,
    /// Of an order for data: how many were wanted, and the size of a packet
    wanted: usize,
    packet: usize,
    /// Data to which those of the order belong
    held: Vec<u8>,
    /// Whether the device may have more to say. Otherwise it ended its data with
    /// a packet that was not full, and the guest has to see that.
    goes_on: bool,
    /// Frames since the guest asked
    silence: u32,
}

/// Where a request to endpoint 0 is
#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    /// Data from the guest, until all are there
    Collect([u8; 8], Vec<u8>),
    /// The order with this number is under way.
    Wait(u32, Expected),
    /// Data for the guest
    Send(Vec<u8>),
    /// Done; the guest has to confirm it, or to ask for the confirmation.
    Done,
    /// This address counts after the confirmation.
    NewAddress(u8),
    Failed(Failure),
}

/// What an answer on endpoint 0 is
enum Expected {
    Nothing,
    /// Data, of which the guest wants so many bytes
    Data(usize),
    /// The description of the device, of which the guest wants some bytes
    Device(usize),
    /// The start of a configuration, which tells how long it is
    ConfigurationHead([u8; 8], usize),
    Configuration(usize),
}

pub struct Handed {
    remote: Box<dyn Remote>,
    speed: Speed,
    address: u8,
    configuration: u8,
    stage: Stage,
    /// By number, with 0x80 for those that send to the guest
    flows: BTreeMap<u8, Flow>,
    /// The real sizes of packets, by the same numbers
    packets: BTreeMap<u8, u16>,
    next_number: u32,
}

impl Handed {
    pub fn new(speed: Speed, remote: Box<dyn Remote>) -> Self {
        Self {
            remote,
            speed,
            address: 0,
            configuration: 0,
            stage: Stage::Idle,
            flows: BTreeMap::new(),
            packets: BTreeMap::new(),
            next_number: 0,
        }
    }

    pub fn is_slow(&self) -> bool {
        self.speed == Speed::Low
    }

    fn order(&mut self, order: Order) -> u32 {
        self.next_number = self.next_number.wrapping_add(1);
        self.remote.order(self.next_number, order);
        self.next_number
    }

    fn cancel(&mut self, number: u32) {
        self.order(Order::Cancel(number));
    }

    /// Takes back a request that the guest does not wait for any more.
    fn leave_stage(&mut self) {
        if let Stage::Wait(number, _) = mem::take(&mut self.stage) {
            self.cancel(number);
        }
    }

    /// Forgets the transfers of all endpoints, or of one.
    fn forget(&mut self, endpoint: Option<u8>) {
        let is_meant = |number: u8| endpoint.is_none_or(|endpoint| endpoint == number);
        let flows = self.flows.extract_if(.., |number, _| is_meant(*number));
        let orders: Vec<u32> = flows
            .filter(|(_, flow)| !flow.is_cancelled)
            .filter_map(|(_, flow)| flow.order)
            .collect();
        orders.into_iter().for_each(|number| self.cancel(number));
    }

    /// Takes the answers that are here.
    fn collect(&mut self) {
        while let Some((number, reply)) = self.remote.reply() {
            if matches!(self.stage, Stage::Wait(waiting, _) if waiting == number) {
                let Stage::Wait(_, expected) = mem::take(&mut self.stage) else {
                    unreachable!("it was just there")
                };
                self.stage = match reply {
                    Ok(data) => self.next_stage(expected, data),
                    Err(failure) => Stage::Failed(failure),
                };
                continue;
            }
            // Others are of transfers that nobody knows any more.
            let mut flows = self.flows.iter_mut();
            let Some((endpoint, flow)) = flows.find(|(_, flow)| flow.order == Some(number)) else {
                continue;
            };
            flow.order = None;
            let is_cancelled = mem::take(&mut flow.is_cancelled);
            if *endpoint & 0x80 == 0 {
                flow.reply = (!is_cancelled).then_some(reply);
                continue;
            }
            let mut data = mem::take(&mut flow.held);
            match reply {
                Ok(new) => {
                    let is_whole = is_cancelled && new.len().is_multiple_of(flow.packet);
                    flow.goes_on = new.len() >= flow.wanted || is_whole;
                    data.extend(new);
                }
                Err(failure) if !is_cancelled => {
                    flow.reply = Some(Err(failure));
                    continue;
                }
                Err(_) => {}
            }
            if !is_cancelled || !data.is_empty() {
                flow.reply = Some(Ok(data));
            }
        }
    }

    fn next_stage(&mut self, expected: Expected, mut data: Vec<u8>) -> Stage {
        let wanted = match expected {
            Expected::Nothing => return Stage::Done,
            Expected::Data(wanted) => wanted,
            Expected::Device(wanted) => {
                self.slow_device(&mut data);
                wanted
            }
            Expected::ConfigurationHead(mut setup, wanted) => {
                let Some(length) = data.get(2..4) else {
                    return Stage::Failed(Failure::Stall);
                };
                setup[6..].copy_from_slice(length);
                let data = vec![];
                let number = self.order(Order::Request { setup, data });
                return Stage::Wait(number, Expected::Configuration(wanted));
            }
            Expected::Configuration(wanted) => {
                data = self.slow_configuration(&data);
                wanted
            }
        };
        data.truncate(wanted);
        Stage::Send(data)
    }

    /// Makes the description of the device one of USB 1.1. Otherwise the guest
    /// would ask what it could do on a faster port.
    fn slow_device(&self, data: &mut [u8]) {
        if self.speed >= Speed::High && data.len() >= 8 {
            data[2..4].copy_from_slice(&0x0110u16.to_le_bytes());
            data[7] = LARGEST_PACKET as u8;
        }
    }

    /// The same for a configuration. Notes how large packets really are.
    fn slow_configuration(&mut self, data: &[u8]) -> Vec<u8> {
        let mut slow = Vec::with_capacity(data.len());
        let mut rest = data;
        while let Some(&length) = rest.first()
            && let Some((part, others)) = rest.split_at_checked(length.into())
            && part.len() >= 2
        {
            rest = others;
            if part[1] == COMPANION && self.speed == Speed::Super {
                continue;
            }
            let start = slow.len();
            slow.extend_from_slice(part);
            if part[1] == ENDPOINT && part.len() >= 7 {
                let size = u16::from_le_bytes([part[4], part[5]]) & 0x7ff;
                // Several settings of an interface can share an endpoint.
                let packet = self.packets.entry(part[2] & 0x8f).or_default();
                *packet = size.max(*packet);
                if self.speed >= Speed::High {
                    let is_isochronous = part[3] & 3 == 1;
                    let largest = if is_isochronous { 1023 } else { LARGEST_PACKET };
                    slow[start + 4..][..2].copy_from_slice(&size.min(largest).to_le_bytes());
                    slow[start + 6] = slow_interval(part[3], part[6]);
                }
            }
        }
        let bytes = u16::try_from(slow.len()).unwrap_or(u16::MAX);
        if let Some(length) = slow.get_mut(2..4) {
            length.copy_from_slice(&bytes.to_le_bytes());
        }
        slow
    }

    /// The first answer to a request, or the order that it needs
    fn start(&mut self, setup: [u8; 8]) -> Stage {
        let [kind, request, value_low, value_high, index, ..] = setup;
        let wanted = usize::from(u16::from_le_bytes([setup[6], setup[7]]));
        let of_length = |length: u16| {
            let mut setup = setup;
            setup[6..].copy_from_slice(&length.to_le_bytes());
            let data = vec![];
            Order::Request { setup, data }
        };
        // Standard requests (9.4)
        let (order, expected) = match (kind, request, value_high) {
            (0x00, 5, _) => return Stage::NewAddress(value_low & 0x7f),
            (0x80, 8, _) => return Stage::Send(vec![self.configuration]),
            (0x00, 9, _) => {
                self.forget(None);
                self.configuration = value_low;
                (Order::Configure(value_low), Expected::Nothing)
            }
            (0x01, 11, _) => {
                let (number, setting) = (index, value_low);
                (Order::Interface { number, setting }, Expected::Nothing)
            }
            (0x02, 1, _) if value_low == 0 => {
                self.forget(Some(index));
                (Order::ClearHalt { endpoint: index }, Expected::Nothing)
            }
            // The port sleeps only for the guest, so nobody has to wake it.
            // The other feature is a test mode, which only ends without power.
            (0x00, 1 | 3, _) if value_low == 1 => return Stage::Done,
            (0x00, 3, _) => return Stage::Failed(Failure::Stall),
            (0x80, 6, DEVICE) => (of_length(DESCRIPTION_BYTES), Expected::Device(wanted)),
            (0x80, 6, CONFIGURATION) => (
                of_length(CONFIGURATION_HEAD),
                Expected::ConfigurationHead(setup, wanted),
            ),
            (0x80, 6, QUALIFIER | OTHER_SPEED | CAPABILITIES) => {
                return Stage::Failed(Failure::Stall);
            }
            _ if kind & 0x80 == 0 && wanted > 0 => return Stage::Collect(setup, vec![]),
            _ => {
                let data = vec![];
                (Order::Request { setup, data }, Expected::Data(wanted))
            }
        };
        Stage::Wait(self.order(order), expected)
    }

    /// Data for the guest, or the confirmation of a request
    fn request_input(&mut self, limit: usize) -> Answer {
        match &mut self.stage {
            Stage::Send(data) => {
                let rest = data.split_off(limit.min(data.len()));
                Answer::Data(mem::replace(data, rest))
            }
            Stage::Done => {
                self.stage = Stage::Idle;
                Answer::Data(vec![])
            }
            Stage::NewAddress(address) => {
                self.address = *address;
                self.stage = Stage::Idle;
                Answer::Data(vec![])
            }
            Stage::Wait(..) => Answer::NotReady,
            Stage::Failed(failure) => (*failure).into(),
            Stage::Idle | Stage::Collect(..) => Answer::Stall,
        }
    }

    fn request_output(&mut self, new: &[u8]) -> Answer {
        match &mut self.stage {
            Stage::Collect(setup, data) => {
                let wanted = usize::from(u16::from_le_bytes([setup[6], setup[7]]));
                data.extend_from_slice(new);
                if data.len() > wanted {
                    self.stage = Stage::Failed(Failure::Stall);
                    return Answer::Stall;
                }
                if data.len() == wanted {
                    let (setup, data) = (*setup, mem::take(data));
                    let number = self.order(Order::Request { setup, data });
                    self.stage = Stage::Wait(number, Expected::Nothing);
                }
                Answer::Data(vec![])
            }
            // The guest has what it wanted.
            Stage::Send(_) | Stage::Idle if new.is_empty() => {
                self.stage = Stage::Idle;
                Answer::Data(vec![])
            }
            Stage::Wait(..) => Answer::NotReady,
            Stage::Failed(failure) => (*failure).into(),
            _ => Answer::Stall,
        }
    }
}

/// Fast devices count eighths of a millisecond, in powers of two.
fn slow_interval(kind: u8, interval: u8) -> u8 {
    if kind & 3 != 3 {
        return interval.min(1);
    }
    let eighths = 1u32 << (interval.clamp(1, 16) - 1);
    (eighths / 8).clamp(1, 255) as u8
}

impl Device for Handed {
    fn reset(&mut self) {
        self.collect();
        self.leave_stage();
        self.forget(None);
        self.address = 0;
        self.configuration = 0;
    }

    fn address(&self) -> u8 {
        self.address
    }

    fn setup(&mut self, request: [u8; 8]) -> Answer {
        self.collect();
        self.leave_stage();
        self.stage = self.start(request);
        Answer::Data(vec![])
    }

    fn input(&mut self, endpoint: u8, limit: usize) -> Answer {
        self.collect();
        if endpoint == 0 {
            return self.request_input(limit);
        }
        let number = endpoint | 0x80;
        let flow = self.flows.entry(number).or_default();
        flow.silence = 0;
        match flow.reply.take() {
            // A part of what the guest wants would look like the end.
            Some(Ok(data)) if flow.goes_on && !data.is_empty() && data.len() < limit => {
                flow.held = data;
            }
            Some(Ok(mut data)) => {
                let rest = data.split_off(limit.min(data.len()));
                if !rest.is_empty() {
                    flow.reply = Some(Ok(rest));
                }
                return Answer::Data(data);
            }
            Some(Err(failure)) => return failure.into(),
            None => {}
        }
        if flow.order.is_none() {
            // Whole packets, because the device sends no smaller ones only
            // because the guest wants less.
            let packet = self.packets.get(&number).copied().unwrap_or(0);
            let packet = usize::from(packet.max(LARGEST_PACKET));
            let missing = limit.saturating_sub(flow.held.len()).max(1);
            let length = missing.next_multiple_of(packet);
            (flow.wanted, flow.packet) = (length, packet);
            let order = self.order(Order::Receive { endpoint, length });
            self.flows.entry(number).or_default().order = Some(order);
        }
        Answer::NotReady
    }

    fn output(&mut self, endpoint: u8, data: &[u8]) -> Answer {
        self.collect();
        if endpoint == 0 {
            return self.request_output(data);
        }
        let flow = self.flows.entry(endpoint).or_default();
        flow.silence = 0;
        let is_same = flow.sent == data;
        if let Some(reply) = flow.reply.take().filter(|_| is_same) {
            return match reply {
                Ok(_) => Answer::Data(vec![]),
                Err(failure) => failure.into(),
            };
        }
        match flow.order {
            None => {
                flow.sent = data.to_vec();
                let data = data.to_vec();
                let order = self.order(Order::Send { endpoint, data });
                self.flows.entry(endpoint).or_default().order = Some(order);
            }
            // The driver has taken the last one back.
            Some(order) if !is_same && !flow.is_cancelled => {
                flow.is_cancelled = true;
                self.cancel(order);
            }
            Some(_) => {}
        }
        Answer::NotReady
    }

    fn takes_transfers(&self) -> bool {
        true
    }
}

impl Handed {
    /// Takes transfers back that the guest does not ask for any more.
    fn end_frame(&mut self) {
        let mut orders = vec![];
        for flow in self.flows.values_mut() {
            flow.silence += 1;
            if let Some(order) = flow.order
                && flow.silence > LONGEST_SILENCE
                && !mem::replace(&mut flow.is_cancelled, true)
            {
                orders.push(order);
            }
        }
        orders.into_iter().for_each(|order| self.cancel(order));
    }
}

/// The ports for such devices
#[derive(Default)]
pub struct HandedPorts(pub [Option<Handed>; Self::PORTS]);

impl HandedPorts {
    pub const PORTS: usize = 2;
}

impl Plugged for HandedPorts {
    fn device(&mut self, port: usize) -> Option<&mut dyn Device> {
        Some(self.0.get_mut(port)?.as_mut()?)
    }

    fn is_slow(&self, port: usize) -> bool {
        let device = self.0.get(port).and_then(Option::as_ref);
        device.is_some_and(Handed::is_slow)
    }

    fn end_frame(&mut self) {
        self.0.iter_mut().flatten().for_each(Handed::end_frame);
    }

    fn restart(&mut self) {
        self.0.iter_mut().flatten().for_each(Device::reset);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Orders = Arc<Mutex<Vec<(u32, Order)>>>;
    type Replies = Arc<Mutex<Vec<(u32, Reply)>>>;

    /// The test plays the device.
    #[derive(Clone, Default)]
    pub struct Made {
        orders: Orders,
        replies: Replies,
    }

    impl Remote for Made {
        fn order(&mut self, number: u32, order: Order) {
            self.orders.lock().unwrap().push((number, order));
        }

        fn reply(&mut self) -> Option<(u32, Reply)> {
            let mut replies = self.replies.lock().unwrap();
            (!replies.is_empty()).then(|| replies.remove(0))
        }
    }

    impl Made {
        /// The only order since the last time
        pub fn take(&self) -> (u32, Order) {
            let mut orders = self.take_all();
            assert_eq!(orders.len(), 1, "{orders:?}");
            orders.remove(0)
        }

        pub fn take_all(&self) -> Vec<(u32, Order)> {
            mem::take(&mut *self.orders.lock().unwrap())
        }

        pub fn answer(&self, number: u32, reply: Reply) {
            self.replies.lock().unwrap().push((number, reply));
        }
    }

    pub fn made(speed: Speed) -> (Handed, Made) {
        let made = Made::default();
        (Handed::new(speed, Box::new(made.clone())), made)
    }

    fn data(bytes: &[u8]) -> Answer {
        Answer::Data(bytes.to_vec())
    }

    fn request(setup: [u8; 8]) -> Order {
        let data = vec![];
        Order::Request { setup, data }
    }

    const DESCRIBE: [u8; 8] = [0x80, 6, 0, DEVICE, 0, 0, 64, 0];
    const CONFIGURATIONS: [u8; 8] = [0x80, 6, 0, CONFIGURATION, 0, 0, 255, 0];
    /// A stick for USB 3: one interface, two endpoints, each with a companion
    const STICK: [u8; 44] = [
        9, 2, 44, 0, 1, 1, 0, 0x80, 50, //
        9, 4, 0, 0, 2, 8, 6, 80, 0, //
        7, 5, 0x81, 2, 0, 4, 0, 6, 0x30, 15, 0, 0, 0, //
        7, 5, 0x02, 2, 0, 4, 0, 6, 0x30, 15, 0, 0, 0,
    ];

    /// Reads the configuration, so that the sizes of packets are known.
    fn read_configuration(device: &mut Handed, made: &Made, all: &[u8]) -> Answer {
        device.setup(CONFIGURATIONS);
        let (number, order) = made.take();
        assert_eq!(order, request([0x80, 6, 0, 2, 0, 0, 9, 0]));
        made.answer(number, Ok(all[..9].to_vec()));
        assert_eq!(device.input(0, 255), Answer::NotReady);
        let (number, order) = made.take();
        assert_eq!(order, request([0x80, 6, 0, 2, 0, 0, all[2], all[3]]));
        made.answer(number, Ok(all.to_vec()));
        device.input(0, 255)
    }

    #[test]
    fn fast_devices_look_slow() {
        let (mut device, made) = made(Speed::Super);
        assert_eq!(device.setup(DESCRIBE), data(&[]));
        assert_eq!(device.input(0, 64), Answer::NotReady);
        let (number, order) = made.take();
        assert_eq!(order, request([0x80, 6, 0, 1, 0, 0, 18, 0]));
        let mut real = [18, 1, 0x20, 3, 0, 0, 0, 9, 1, 2, 3, 4, 5, 6, 1, 2, 3, 1];
        made.answer(number, Ok(real.to_vec()));
        real[2..4].copy_from_slice(&[0x10, 1]);
        real[7] = 64;
        assert_eq!(device.input(0, 8), data(&real[..8]));
        assert_eq!(device.input(0, 64), data(&real[8..]));
        assert_eq!(device.output(0, &[]), data(&[]));

        let slow = [
            &[9, 2, 32, 0][..],
            &STICK[4..18],
            &[7, 5, 0x81, 2, 64, 0, 0],
            &[7, 5, 0x02, 2, 64, 0, 0],
        ];
        let answer = read_configuration(&mut device, &made, &STICK);
        assert_eq!(answer, data(&slow.concat()));
        // Nothing tells the guest that there is more.
        for kind in [QUALIFIER, OTHER_SPEED, CAPABILITIES] {
            device.setup([0x80, 6, 0, kind, 0, 0, 10, 0]);
            assert_eq!(device.input(0, 10), Answer::Stall);
        }
        assert!(made.take_all().is_empty());
        for (fast, slow) in [(1, 1), (4, 1), (7, 8), (16, 255), (0, 1), (255, 255)] {
            assert_eq!(slow_interval(3, fast), slow);
        }
    }

    #[test]
    fn slow_devices_stay_as_they_are() {
        let (mut device, made) = made(Speed::Full);
        device.setup(DESCRIBE);
        let real = [18, 1, 0, 2, 0, 0, 0, 8, 1, 2, 3, 4, 5, 6, 1, 2, 3, 1];
        made.answer(made.take().0, Ok(real.to_vec()));
        assert_eq!(device.input(0, 64), data(&real));
        let mut mouse = [9, 2, 25, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 1, 3, 1, 2, 0].to_vec();
        mouse.extend([7, 5, 0x81, 3, 5, 0, 10]);
        assert_eq!(read_configuration(&mut device, &made, &mouse), data(&mouse));
    }

    #[test]
    fn strange_descriptions_are_harmless() {
        for length in 0..STICK.len() {
            for (place, value) in [
                (0, 0),
                (0, 255),
                (2, 0),
                (3, 255),
                (18, 0),
                (18, 1),
                (18, 6),
            ] {
                let (mut device, made) = made(Speed::Super);
                device.setup(CONFIGURATIONS);
                let mut bad = STICK;
                bad[place] = value;
                let bad = &bad[..length];
                for _ in 0..2 {
                    for (number, _) in made.take_all() {
                        made.answer(number, Ok(bad.to_vec()));
                    }
                    device.input(0, 255);
                }
                assert_ne!(device.input(0, 255), Answer::NotReady);
            }
        }
    }

    #[test]
    fn a_leftover_is_not_the_end() {
        let (mut device, made) = made(Speed::Super);
        read_configuration(&mut device, &made, &STICK);
        let receive = |length| Order::Receive {
            endpoint: 1,
            length,
        };
        let all: Vec<u8> = (0..7680u32).map(|byte| (byte / 7) as u8).collect();
        // Mac OS 9 reads 15 sectors in two pieces.
        assert_eq!(device.input(1, 4288), Answer::NotReady);
        let (number, order) = made.take();
        assert_eq!(order, receive(5120));
        made.answer(number, Ok(all[..5120].to_vec()));
        assert_eq!(device.input(1, 4288), data(&all[..4288]));
        assert_eq!(device.input(1, 3392), Answer::NotReady);
        let (number, order) = made.take();
        assert_eq!(order, receive(3072));
        // If that is taken back, nothing is lost.
        for _ in 0..=LONGEST_SILENCE {
            device.end_frame();
        }
        assert_eq!(made.take().1, Order::Cancel(number));
        made.answer(number, Err(Failure::Silent));
        assert_eq!(device.input(1, 3392), Answer::NotReady);
        let (number, order) = made.take();
        assert_eq!(order, receive(3072));
        made.answer(number, Ok(all[5120..].to_vec()));
        assert_eq!(device.input(1, 3392), data(&all[4288..]));

        // Here the device has ended, so the guest gets what is left.
        assert_eq!(device.input(1, 64), Answer::NotReady);
        let (number, _) = made.take();
        made.answer(number, Ok(all[..100].to_vec()));
        assert_eq!(device.input(1, 64), data(&all[..64]));
        assert_eq!(device.input(1, 64), data(&all[64..100]));

        // An error comes instead of the data before it.
        device.input(1, 64);
        let (number, _) = made.take();
        made.answer(number, Ok(all[..1024].to_vec()));
        assert_eq!(device.input(1, 1000), data(&all[..1000]));
        assert_eq!(device.input(1, 100), Answer::NotReady);
        made.answer(made.take().0, Err(Failure::Stall));
        assert_eq!(device.input(1, 100), Answer::Stall);
        assert_eq!(device.input(1, 100), Answer::NotReady);
        assert_eq!(made.take().1, receive(1024));
    }

    #[test]
    fn requests_reach_the_device() {
        let (mut device, made) = made(Speed::Full);
        // The address is only between the guest and the port.
        device.setup([0, 5, 7, 0, 0, 0, 0, 0]);
        assert_eq!(device.address(), 0);
        assert_eq!(device.input(0, 0), data(&[]));
        assert_eq!(device.address(), 7);
        assert!(made.take_all().is_empty());

        for (setup, order) in [
            ([0, 9, 1, 0, 0, 0, 0, 0], Order::Configure(1)),
            (
                [1, 11, 2, 0, 3, 0, 0, 0],
                Order::Interface {
                    number: 3,
                    setting: 2,
                },
            ),
            (
                [2, 1, 0, 0, 0x81, 0, 0, 0],
                Order::ClearHalt { endpoint: 0x81 },
            ),
            // The reset of a stick
            (
                [0x21, 0xff, 0, 0, 0, 0, 0, 0],
                request([0x21, 0xff, 0, 0, 0, 0, 0, 0]),
            ),
        ] {
            device.setup(setup);
            let (number, real) = made.take();
            assert_eq!(real, order);
            assert_eq!(device.input(0, 0), Answer::NotReady);
            made.answer(number, Ok(vec![]));
            assert_eq!(device.input(0, 0), data(&[]));
        }
        device.setup([0x80, 8, 0, 0, 0, 0, 1, 0]);
        assert_eq!(device.input(0, 1), data(&[1]));

        // Data for the device go there in one piece.
        let setup = [0x21, 9, 0, 2, 0, 0, 3, 0];
        device.setup(setup);
        assert_eq!(device.output(0, &[1, 2]), data(&[]));
        assert!(made.take_all().is_empty());
        assert_eq!(device.output(0, &[3]), data(&[]));
        let (number, order) = made.take();
        let bytes = vec![1, 2, 3];
        assert_eq!(order, Order::Request { setup, data: bytes });
        made.answer(number, Err(Failure::Stall));
        assert_eq!(device.input(0, 0), Answer::Stall);

        // A new request takes the old one back, whose answer means nothing.
        device.setup([0xc0, 1, 0, 0, 0, 0, 4, 0]);
        let (old, _) = made.take();
        device.setup([0xc0, 2, 0, 0, 0, 0, 4, 0]);
        let orders = made.take_all();
        assert_eq!(orders[0].1, Order::Cancel(old));
        made.answer(old, Ok(vec![1; 4]));
        assert_eq!(device.input(0, 4), Answer::NotReady);
        // And nobody gets more than was asked for.
        made.answer(orders[1].0, Ok(vec![2; 9]));
        assert_eq!(device.input(0, 8), data(&[2; 4]));

        device.reset();
        assert_eq!(device.address(), 0);
    }

    #[test]
    fn transfers_wait_for_the_device() {
        let (mut device, made) = made(Speed::High);
        let mut stick = STICK;
        (stick[23], stick[36]) = (2, 2);
        read_configuration(&mut device, &made, &stick);

        // 13 bytes are wanted, but the device may send a whole packet.
        assert_eq!(device.input(1, 13), Answer::NotReady);
        assert_eq!(device.input(1, 13), Answer::NotReady);
        let (number, order) = made.take();
        let (endpoint, length) = (1, 512);
        assert_eq!(order, Order::Receive { endpoint, length });
        // What is too much is there for the next transfer.
        made.answer(number, Ok((0..20).collect()));
        assert_eq!(device.input(1, 13), Answer::Data((0..13).collect()));
        assert_eq!(device.input(1, 13), Answer::Data((13..20).collect()));

        let block = vec![5; 4096];
        assert_eq!(device.output(2, &block), Answer::NotReady);
        assert_eq!(device.output(2, &block), Answer::NotReady);
        let (number, order) = made.take();
        let (endpoint, data) = (2, block.clone());
        assert_eq!(order, Order::Send { endpoint, data });
        made.answer(number, Ok(vec![]));
        assert_eq!(device.output(2, &block), Answer::Data(vec![]));
        // The same bytes again are a new transfer.
        assert_eq!(device.output(2, &block), Answer::NotReady);
        let (first, _) = made.take();
        // Another one: the driver has taken that back, but the device may still
        // be at it.
        assert_eq!(device.output(2, &[6]), Answer::NotReady);
        assert_eq!(device.output(2, &[6]), Answer::NotReady);
        assert_eq!(made.take().1, Order::Cancel(first));
        made.answer(first, Err(Failure::Silent));
        assert_eq!(device.output(2, &[6]), Answer::NotReady);
        let (number, order) = made.take();
        let (endpoint, data) = (2, vec![6]);
        assert_eq!(order, Order::Send { endpoint, data });
        made.answer(number, Err(Failure::Stall));
        assert_eq!(device.output(2, &[6]), Answer::Stall);
    }

    #[test]
    fn forgotten_transfers_are_taken_back() {
        let (mut device, made) = made(Speed::Full);
        device.input(1, 64);
        let (number, _) = made.take();
        (0..LONGEST_SILENCE).for_each(|_| device.end_frame());
        assert!(made.take_all().is_empty());
        (0..3).for_each(|_| device.end_frame());
        assert_eq!(made.take().1, Order::Cancel(number));
        // What came meanwhile is not lost.
        assert_eq!(device.input(1, 64), Answer::NotReady);
        made.answer(number, Ok(vec![1, 2]));
        assert_eq!(device.input(1, 64), Answer::Data(vec![1, 2]));
        // After a cancelled one without data, the next question asks anew.
        device.input(1, 64);
        let (number, _) = made.take();
        (0..=LONGEST_SILENCE).for_each(|_| device.end_frame());
        made.take();
        made.answer(number, Err(Failure::Silent));
        assert_eq!(device.input(1, 64), Answer::NotReady);
        assert!(matches!(made.take().1, Order::Receive { .. }));
    }
}
