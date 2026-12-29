//! What a machine consists of, in a file that people can read.

use crate::{real_disks::RealDisk, trash::size};
use serde::{Deserialize, Serialize};
use std::{
    collections::hash_map::RandomState,
    fmt,
    hash::{BuildHasher, Hasher},
    net::Ipv4Addr,
    path::Path,
    str::FromStr,
};
use vblub_net::{Addresses, HomeNetwork};

/// Raised when an older manager could not use the file any more, which includes
/// every new field and value. Files of older versions can still be read.
pub(crate) const VERSION: u32 = 21;
/// Of files that have nothing new, so that the managers before can read them. Between both
/// is one that only Version 2 of vBlub writes.
pub(crate) const USUAL_VERSION: u32 = 19;

/// Whether this version of vBlub knows everything in settings with this number
fn can_read(version: u64) -> bool {
    (1..=u64::from(USUAL_VERSION)).contains(&version) || version == u64::from(VERSION)
}

/// What a person reads who opens a machine with an older version of vBlub than before
pub(crate) fn is_from_newer(what: &str, version: u32) -> String {
    format!(
        "A newer version of vBlub made or changed {what} (format {version}). This version cannot \
         use it and leaves it as it is."
    )
}

/// The number of settings that a newer version of vBlub wrote, and the name of the machine
/// if they still have one that this version understands
pub(crate) fn of_newer(json: &[u8]) -> Option<(u32, Option<String>)> {
    /// The rest may look different in others.
    #[derive(Deserialize)]
    struct Newer {
        version: u32,
        #[serde(default)]
        name: serde_json::Value,
    }
    let Newer { version, name } = serde_json::from_slice(json).ok()?;
    if version == 0 || can_read(version.into()) {
        return None;
    }
    let name = name.as_str().filter(|name| check_name(name, "").is_ok());
    Some((version, name.map(Into::into)))
}

pub(crate) const MAX_NAME: usize = 100;
pub const MAX_PLACE: u32 = 99;
/// Seconds
pub const MAX_HEAD_START: u32 = 600;

/// What a machine is meant to run. It decides what the machine's clock shows,
/// which is the local time only for Mac OS 9. Everything else stays as it is, but
/// can turn out not to suit the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum System {
    /// Earlier versions told two of them apart.
    #[serde(rename = "mac-os-x", alias = "leopard", alias = "tiger")]
    MacOsX,
    #[serde(rename = "mac-os-9")]
    MacOs9,
    #[default]
    Other,
}

impl System {
    pub const ALL: [Self; 3] = [Self::MacOsX, Self::MacOs9, Self::Other];

    /// As the command line writes it
    pub fn name(self) -> &'static str {
        match self {
            Self::MacOsX => "mac-os-x",
            Self::MacOs9 => "mac-os-9",
            Self::Other => "other",
        }
    }

    /// Also from the words of earlier versions
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "leopard" | "tiger" => Some(Self::MacOsX),
            _ => Self::ALL.into_iter().find(|system| system.name() == name),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MacOsX => "Mac OS X",
            Self::MacOs9 => "Classic Mac OS",
            Self::Other => "Something else",
        }
    }

    /// What a new machine gets. Mac OS 9.1 needs the 7400, 9.2.2 runs on both.
    pub fn suggested_processor(self) -> Processor {
        match self {
            Self::MacOs9 => Processor::Ppc7400,
            Self::MacOsX | Self::Other => Processor::Ppc7455,
        }
    }

    /// Megabytes for a new machine
    pub fn suggested_memory(self) -> u32 {
        match self {
            Self::MacOsX | Self::Other => 1024,
            Self::MacOs9 => 256,
        }
    }

    /// The same for its disk, in gigabytes
    pub fn suggested_disk(self) -> u32 {
        match self {
            Self::MacOs9 => 10,
            Self::MacOsX | Self::Other => 20,
        }
    }

    fn is_other(&self) -> bool {
        *self == Self::Other
    }
}

/// The size of a memory for people. They count it in powers of 2.
pub fn memory(megabytes: u32) -> String {
    match megabytes {
        1024.. if megabytes.is_multiple_of(256) => format!("{} GB", f64::from(megabytes) / 1024.0),
        _ => format!("{megabytes} MB"),
    }
}

/// The hard disk of a machine, a file in its folder
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Disk {
    None,
    /// Takes space as the guest fills it (QCOW2)
    Growing,
    /// Has its full size from the start (raw)
    Fixed,
}

impl Disk {
    /// The name of its file
    pub fn file(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Growing => Some("disk.qcow2"),
            Self::Fixed => Some("disk.img"),
        }
    }

    /// The name of the file if it is the second disk
    pub fn second_file(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Growing => Some("disk2.qcow2"),
            Self::Fixed => Some("disk2.img"),
        }
    }

    /// The name of the file of the first or second disk
    pub(crate) fn file_at(self, is_second: bool) -> Option<&'static str> {
        if is_second {
            self.second_file()
        } else {
            self.file()
        }
    }

    fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// Its format as `vblub` calls it
    pub(crate) fn format(self) -> &'static str {
        match self {
            Self::Growing => "qcow2",
            Self::None | Self::Fixed => "raw",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Network {
    /// No cable is connected.
    None,
    /// The guest gets an address, but there is nothing to reach.
    Isolated,
    /// The guest reaches the internet, but neither this computer nor its
    /// neighbours, and nobody reaches the guest.
    Nat,
    /// The guest reaches those of other machines with the same
    /// [`SharedNetwork`], and nothing else.
    Between,
    /// The guest reaches the ports of this computer in [`Settings::reach`], and
    /// nothing else.
    Host,
}

impl Network {
    /// As people and `vblub` write it
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Isolated => "isolated",
            Self::Nat => "nat",
            Self::Between => "between",
            Self::Host => "host",
        }
    }

    /// Whether vBlub itself answers in it, so that it can offer a folder, and
    /// other addresses
    pub fn can_share(self) -> bool {
        matches!(self, Self::Isolated | Self::Nat | Self::Host)
    }

    /// Whether ports of this computer can lead to the guest
    pub fn can_forward(self) -> bool {
        matches!(self, Self::Nat | Self::Host)
    }
}

/// Which connection the guest seems to have. All but the first one are as slow as
/// in its time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Quality {
    /// As fast as this computer allows
    #[default]
    Full,
    Dsl,
    Isdn,
    Modem,
    BadWifi,
}

impl Quality {
    pub const ALL: [Self; 5] = [
        Self::Full,
        Self::Dsl,
        Self::Isdn,
        Self::Modem,
        Self::BadWifi,
    ];

    /// As people and `vblub` write it
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Dsl => "dsl",
            Self::Isdn => "isdn",
            Self::Modem => "modem",
            Self::BadWifi => "bad-wifi",
        }
    }

    fn is_full(&self) -> bool {
        *self == Self::Full
    }
}

/// What the guest is told about its network instead of the usual addresses. vBlub
/// plays the router and the name servers. Which ones are possible, `vblub_net`
/// knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OwnAddresses {
    pub machine: Ipv4Addr,
    /// Without one, it is the first address of the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<Ipv4Addr>,
    /// Without any, it is the router.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name_servers: Vec<Ipv4Addr>,
}

impl OwnAddresses {
    pub fn check(&self) -> Result<Addresses, String> {
        Addresses::new(self.machine, self.router, &self.name_servers)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sound {
    /// The guest has its sound chip, but nobody hears it.
    #[default]
    None,
    /// Heard on this computer's speakers
    Speakers,
}

impl Sound {
    /// As people and `vblub` write it
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Speakers => "speakers",
        }
    }

    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// What a game controller of this computer does while the machine has the keyboard
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Controller {
    #[default]
    None,
    /// Its buttons press keys, which every game knows.
    Keys,
    /// The machine has a gamepad, which does what the controller does.
    Gamepad,
}

impl Controller {
    pub const ALL: [Self; 3] = [Self::None, Self::Keys, Self::Gamepad];

    /// As people write it
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Keys => "keys",
            Self::Gamepad => "gamepad",
        }
    }

    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// A real disk as it can be recognized when it is plugged in again. Its texts come
/// from the disk, so they can be anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ChosenDisk {
    /// Maker and model
    pub model: String,
    /// Many adapters have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// In bytes
    pub size: u64,
}

impl ChosenDisk {
    pub fn new(disk: &RealDisk) -> Self {
        let short = |text: &str| text.chars().take(MAX_NAME).collect();
        Self {
            model: short(&disk.model),
            serial: disk.serial.as_deref().map(short),
            size: disk.size,
        }
    }

    pub fn fits(&self, disk: &RealDisk) -> bool {
        *self == Self::new(disk)
    }

    fn check(&self) -> Result<(), String> {
        let texts = [Some(&self.model), self.serial.as_ref()];
        let is_possible =
            |text: &String| text.chars().count() <= MAX_NAME && !text.chars().any(char::is_control);
        if !texts.into_iter().flatten().all(is_possible)
            || self.size == 0
            || !self.size.is_multiple_of(512)
        {
            return Err("this cannot be a real disk".into());
        }
        Ok(())
    }
}

impl fmt::Display for ChosenDisk {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let model = match self.model.as_str() {
            "" => "a disk without a name",
            model => model,
        };
        write!(f, "{model} ({})", size(self.size))
    }
}

/// Which programs of this computer come first if it is too busy for all. Only
/// down from the usual, because more needs the rights of an administrator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    #[default]
    Normal,
    /// After other programs
    Low,
    /// Only with what all others leave
    Lowest,
}

impl Priority {
    pub const ALL: [Self; 3] = [Self::Normal, Self::Low, Self::Lowest];

    /// As people write it
    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Low => "low",
            Self::Lowest => "lowest",
        }
    }

    fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

/// The kind of G4. A saved machine goes on with the one that it has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Processor {
    /// The first one, which systems from before the 7455 need
    #[serde(rename = "7400")]
    Ppc7400,
    #[default]
    #[serde(rename = "7455")]
    Ppc7455,
}

impl Processor {
    pub const ALL: [Self; 2] = [Self::Ppc7455, Self::Ppc7400];

    /// As people and `vblub` write it
    pub fn name(self) -> &'static str {
        match self {
            Self::Ppc7400 => "7400",
            Self::Ppc7455 => "7455",
        }
    }

    fn is_usual(&self) -> bool {
        *self == Self::default()
    }
}

/// Also of ports that the guest reaches
pub const MAX_FORWARDS: usize = 16;
/// Many systems keep those below for themselves.
const FIRST_FORWARD: u16 = 1024;

/// A port of this computer that leads to one of the machine. Only programs on
/// this computer can use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Forward {
    pub here: u16,
    pub machine: u16,
}

impl fmt::Display for Forward {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}", self.here, self.machine)
    }
}

impl FromStr for Forward {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let ports = text.split_once(':').and_then(|(here, machine)| {
            Some(Self {
                here: here.parse().ok()?,
                machine: machine.parse().ok()?,
            })
        });
        ports.ok_or(format!(
            "{text:?} is not like 8080:80, with ports up to 65535"
        ))
    }
}

/// A port of this computer that the guest reaches, at its router
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Reach {
    /// The one that the guest uses
    pub machine: u16,
    pub here: u16,
}

impl fmt::Display for Reach {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.machine == self.here {
            write!(f, "{}", self.here)
        } else {
            write!(f, "{}:{}", self.machine, self.here)
        }
    }
}

impl FromStr for Reach {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (machine, here) = text.split_once(':').unwrap_or((text, text));
        match (machine.parse(), here.parse()) {
            (Ok(machine), Ok(here)) => Ok(Self { machine, here }),
            _ => Err(format!(
                "{text:?} is not like 8080 or 8080:80, with ports up to 65535"
            )),
        }
    }
}

/// The name of a [`SharedNetwork`] for which nobody chose another one
pub const DEFAULT_NETWORK: &str = "Machines";
/// The largest [`SharedNetwork::number`]
pub const MAX_NUMBER: u8 = 250;

/// A network between machines of this library
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SharedNetwork {
    /// Who has the same meets there. Small and capital letters are the same.
    pub name: String,
    /// The guest gets the address 10.0.3.`number`. The library replaces 0 with
    /// one that no other machine has.
    pub number: u8,
}

impl SharedNetwork {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        Self { name, number: 0 }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        self.name.to_lowercase() == other.name.to_lowercase()
    }

    /// None until it has one
    pub fn address(&self) -> Option<String> {
        (self.number != 0).then(|| format!("10.0.3.{}", self.number))
    }

    /// The name of a folder for it. Those of different networks differ.
    pub(crate) fn folder(&self) -> String {
        // FNV-1a, which will stay the same
        let bytes = self.name.to_lowercase().into_bytes();
        let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
        });
        format!("{hash:016x}")
    }
}

/// The address of a network card. In the file it looks like
/// `02:12:34:56:78:9a`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MacAddress([u8; 6]);

impl MacAddress {
    /// An address that no manufacturer gave to a card
    pub fn random() -> Self {
        // The standard library starts each of these with random numbers.
        let number = RandomState::new().build_hasher().finish();
        let [mut first, second, third, fourth, fifth, sixth, ..] = number.to_be_bytes();
        // Chosen locally, and not the address of a group
        first = first & !3 | 2;
        Self([first, second, third, fourth, fifth, sixth])
    }
}

impl fmt::Display for MacAddress {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let parts = self.0.map(|byte| format!("{byte:02x}"));
        write!(f, "{}", parts.join(":"))
    }
}

impl From<MacAddress> for String {
    fn from(address: MacAddress) -> Self {
        address.to_string()
    }
}

impl TryFrom<String> for MacAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let byte = |part: &str| {
            let is_number = part.len() == 2 && part.bytes().all(|c| c.is_ascii_hexdigit());
            is_number.then(|| u8::from_str_radix(part, 16).ok())?
        };
        let bytes: Option<Vec<u8>> = text.split(':').map(byte).collect();
        let address: Option<[u8; 6]> = bytes.and_then(|bytes| bytes.try_into().ok());
        match address {
            Some(address) if address[0] & 1 == 0 && address != [0; 6] => Ok(Self(address)),
            _ => Err(format!("{text:?} is not the address of a network card")),
        }
    }
}

/// Machines that start one after the other
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Group {
    /// The same for all of its machines, except for small and capital letters
    pub name: String,
    /// Those with lower numbers start first; the name decides between equal ones.
    pub place: u32,
    /// How many seconds the next machine waits after this one started
    pub head_start: u32,
}

impl Group {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            place: 1,
            head_start: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Settings {
    pub name: String,
    #[serde(default, skip_serializing_if = "System::is_other")]
    pub system: System,
    /// Against accidents: nothing else can change until this does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Only a pattern for clones: it cannot start, and nothing else can change
    /// until this does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub template: bool,
    /// Each shutdown destroys what changed since this was switched on; see
    /// `discard`. Not among the things that [`crate::Library::change`] changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discards_changes: bool,
    /// Like all paths here complete, and never written to
    pub firmware: String,
    /// Megabytes of RAM
    pub memory: u32,
    #[serde(default, skip_serializing_if = "Processor::is_usual")]
    pub processor: Processor,
    pub disk: Disk,
    #[serde(default = "no_disk", skip_serializing_if = "Disk::is_none")]
    pub second_disk: Disk,
    /// A disk of this computer that the machine reads. What it changes there is
    /// forgotten when it is switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_disk: Option<ChosenDisk>,
    pub network: Network,
    #[serde(default, skip_serializing_if = "Quality::is_full")]
    pub quality: Quality,
    /// Only where [`Network::can_share`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addresses: Option<OwnAddresses>,
    /// Only with [`Network::Host`]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reach: Vec<Reach>,
    /// Only where [`Network::can_forward`]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<Forward>,
    /// The network whose computers may use the forwarded ports, too. Only with
    /// [`Network::Nat`]
    #[serde(default, skip_serializing_if = "Option::is_none", with = "as_text")]
    pub open_to: Option<HomeNetwork>,
    /// A folder of this computer that the guest can read, over its network; see
    /// [`Network::can_share`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_folder: Option<String>,
    /// Exactly with [`Network::Between`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_network: Option<SharedNetwork>,
    /// Has to be different for every machine, also for a copy of one, and stays
    /// the same otherwise.
    pub mac_address: MacAddress,
    #[serde(default, skip_serializing_if = "Sound::is_none")]
    pub sound: Sound,
    #[serde(default, skip_serializing_if = "Controller::is_none")]
    pub controller: Controller,
    /// Two more USB ports, for devices of this computer
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub usb_ports: bool,
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    pub priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvd: Option<String>,
    /// None leaves them as the guest set them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_arguments: Option<String>,
    /// ROM of the graphics card; without it, the machine has the simple one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_rom: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Group>,
}

#[derive(Serialize)]
struct Written<'a> {
    version: u32,
    #[serde(flatten)]
    settings: &'a Settings,
}

/// For a network in a file
mod as_text {
    use super::HomeNetwork;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        network: &Option<HomeNetwork>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        match network {
            Some(network) => to.collect_str(network),
            None => to.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Option<HomeNetwork>, D::Error> {
        let text = String::deserialize(from)?;
        text.parse().map(Some).map_err(D::Error::custom)
    }
}

fn no_disk() -> Disk {
    Disk::None
}

pub(crate) fn check_name(name: &str, of: &str) -> Result<(), String> {
    if name.trim() != name || name.is_empty() {
        return Err(format!(
            "{of} needs a name that does not start or end with spaces"
        ));
    }
    if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(format!(
            "a name can have {MAX_NAME} characters and only visible ones"
        ));
    }
    Ok(())
}

impl Settings {
    /// Of a new machine: with a growing disk, without internet, and nothing in it that
    /// somebody has to choose
    pub fn new(name: String, system: System, firmware: String) -> Self {
        Self {
            name,
            system,
            locked: false,
            template: false,
            discards_changes: false,
            firmware,
            memory: system.suggested_memory(),
            processor: system.suggested_processor(),
            disk: Disk::Growing,
            second_disk: Disk::None,
            real_disk: None,
            network: Network::Isolated,
            quality: Quality::Full,
            addresses: None,
            reach: vec![],
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            shared_network: None,
            mac_address: MacAddress::random(),
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            dvd: None,
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(firmware: String, disk: Disk) -> Self {
        Self {
            memory: 64,
            disk,
            ..Self::new("Test".into(), System::Other, firmware)
        }
    }

    pub fn is_in_group(&self, name: &str) -> bool {
        let group = self.group.as_ref();
        group.is_some_and(|group| group.name.to_lowercase() == name.to_lowercase())
    }

    /// The names of the files of its hard disks
    pub fn disk_files(&self) -> impl Iterator<Item = &'static str> + use<> {
        let files = [self.disk.file(), self.second_disk.second_file()];
        files.into_iter().flatten()
    }

    pub(crate) fn disk_at(&self, is_second: bool) -> Disk {
        if is_second {
            self.second_disk
        } else {
            self.disk
        }
    }

    pub(crate) fn set_disk_at(&mut self, is_second: bool, disk: Disk) {
        if is_second {
            self.second_disk = disk;
        } else {
            self.disk = disk;
        }
    }

    /// Sorts the machines of a group as they start.
    pub fn start_order(&self) -> (u32, String) {
        let place = self.group.as_ref().map_or(0, |group| group.place);
        (place, self.name.to_lowercase())
    }

    /// Explains the first impossible value.
    pub fn check(&self) -> Result<(), String> {
        check_name(&self.name, "a machine")?;
        if let Some(disk) = &self.real_disk {
            disk.check()?;
        }
        if let Some(group) = &self.group {
            check_name(&group.name, "a group")?;
            if !(1..=MAX_PLACE).contains(&group.place) {
                return Err(format!("the place in a group must be 1 to {MAX_PLACE}"));
            }
            if group.head_start > MAX_HEAD_START {
                return Err(format!(
                    "the head start must be 0 to {MAX_HEAD_START} seconds"
                ));
            }
        }
        if !(1..=2048).contains(&self.memory) {
            return Err("the memory must be 1 to 2048 megabytes".into());
        }
        self.check_forwards()?;
        self.check_reach()?;
        if self.shared_folder.is_some() && !self.network.can_share() {
            return Err("a shared folder needs the network isolated, nat or host".into());
        }
        if let Some(addresses) = &self.addresses {
            if !self.network.can_share() {
                return Err("own addresses need the network isolated, nat or host".into());
            }
            addresses.check()?;
        }
        if !self.quality.is_full() && self.network == Network::None {
            return Err("without a cable, the connection has no quality".into());
        }
        if self.shared_network.is_some() != (self.network == Network::Between) {
            return Err("the network between needs a name, and only this one has one".into());
        }
        if let Some(network) = &self.shared_network {
            check_name(&network.name, "a network")?;
            if network.number > MAX_NUMBER {
                return Err(format!("the number in a network must be 1 to {MAX_NUMBER}"));
            }
        }
        let paths = [
            Some(&self.firmware),
            self.dvd.as_ref(),
            self.gpu_rom.as_ref(),
            self.shared_folder.as_ref(),
        ];
        for path in paths.into_iter().flatten() {
            if !Path::new(path).is_absolute() {
                return Err(format!("{path:?} is not a complete path"));
            }
        }
        Ok(())
    }

    fn check_forwards(&self) -> Result<(), String> {
        let forwards = &self.forwards;
        if !forwards.is_empty() && !self.network.can_forward() {
            return Err("forwarded ports need the network nat or host".into());
        }
        if self.open_to.is_some() && forwards.is_empty() {
            return Err("without a forwarded port, nothing can be open to a network".into());
        }
        if self.open_to.is_some() && self.network != Network::Nat {
            return Err("only with the network nat, ports can be open to a network".into());
        }
        if forwards.len() > MAX_FORWARDS {
            return Err(format!("a machine can have {MAX_FORWARDS} forwarded ports"));
        }
        for (n, forward) in forwards.iter().enumerate() {
            let here = forward.here;
            if here < FIRST_FORWARD || forward.machine == 0 {
                return Err(format!(
                    "a forwarded port must be {FIRST_FORWARD} to 65535 on this computer, and 1 to \
                     65535 in the machine"
                ));
            }
            if forwards[..n].iter().any(|other| other.here == here) {
                return Err(format!("port {here} of this computer is forwarded twice"));
            }
        }
        Ok(())
    }

    fn check_reach(&self) -> Result<(), String> {
        let reach = &self.reach;
        if !reach.is_empty() && self.network != Network::Host {
            return Err("reaching ports of this computer needs the network host".into());
        }
        if reach.len() > MAX_FORWARDS {
            return Err(format!(
                "a machine can reach {MAX_FORWARDS} ports of this computer"
            ));
        }
        for (n, Reach { machine, here }) in reach.iter().enumerate() {
            if *machine == 0 || *here == 0 {
                return Err("a port must be 1 to 65535".into());
            }
            if reach[..n].iter().any(|other| other.machine == *machine) {
                return Err(format!("the machine uses port {machine} twice"));
            }
            if self.forwards.iter().any(|forward| forward.here == *here) {
                return Err(format!(
                    "port {here} of this computer is forwarded to the machine, so the machine \
                     would reach itself"
                ));
            }
        }
        Ok(())
    }

    /// Whether managers from before [`VERSION`] can read them
    pub(crate) fn are_usual(&self) -> bool {
        self.system != System::MacOsX
    }

    pub fn to_json(&self) -> Vec<u8> {
        let written = Written {
            version: match self.are_usual() {
                true => USUAL_VERSION,
                false => VERSION,
            },
            settings: self,
        };
        let mut json = serde_json::to_vec_pretty(&written).expect("texts and numbers");
        json.push(b'\n');
        json
    }

    pub fn from_json(json: &[u8]) -> Result<Self, String> {
        let damaged = |error| format!("is damaged: {error}");
        // The version comes first: the rest may look different in others.
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(json).map_err(damaged)?;
        let version = fields.remove("version");
        match version.as_ref().and_then(serde_json::Value::as_u64) {
            Some(version) if can_read(version) => {}
            Some(version) => {
                return Err(format!(
                    "belongs to another version of vBlub (format {version})"
                ));
            }
            None => return Err("is damaged: it has no version".into()),
        }
        let settings: Self = serde_json::from_value(fields.into()).map_err(damaged)?;
        settings
            .check()
            .map_err(|problem| format!("is damaged: {problem}"))?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Settings {
        let path = |name| std::path::absolute(name).unwrap().to_str().unwrap().into();
        Settings {
            name: "Büro \"1\"".into(),
            system: System::MacOs9,
            locked: true,
            template: true,
            discards_changes: true,
            firmware: path("rom"),
            memory: 512,
            processor: Processor::Ppc7400,
            disk: Disk::Growing,
            second_disk: Disk::Fixed,
            real_disk: Some(ChosenDisk {
                model: "Old Disk".into(),
                serial: Some("123".into()),
                size: 40 << 30,
            }),
            network: Network::Nat,
            quality: Quality::BadWifi,
            addresses: Some(OwnAddresses {
                machine: [192, 168, 50, 20].into(),
                router: Some([192, 168, 50, 254].into()),
                name_servers: vec![[192, 168, 50, 7].into()],
            }),
            reach: vec![],
            forwards: vec![Forward {
                here: 8080,
                machine: 80,
            }],
            open_to: Some("192.168.1.0/24".parse().unwrap()),
            shared_folder: Some(path("shared")),
            shared_network: None,
            mac_address: MacAddress([2, 0x12, 0x34, 0x56, 0x78, 0x9a]),
            sound: Sound::Speakers,
            controller: Controller::Keys,
            usb_ports: true,
            priority: Priority::Normal,
            dvd: Some(path("dvd")),
            boot_arguments: Some("-v".into()),
            gpu_rom: None,
            group: Some(Group::new("Büro")),
        }
    }

    #[test]
    fn memories_are_readable() {
        let texts = [1, 512, 1000, 1024, 1025, 1536, 2048, 2304].map(memory);
        let expected = [
            "1 MB", "512 MB", "1000 MB", "1 GB", "1025 MB", "1.5 GB", "2 GB", "2.25 GB",
        ];
        assert_eq!(texts, expected);
    }

    #[test]
    fn settings_survive_their_file() {
        let small = Settings {
            dvd: None,
            boot_arguments: None,
            disk: Disk::None,
            second_disk: Disk::None,
            real_disk: None,
            network: Network::None,
            quality: Quality::Full,
            addresses: None,
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            system: System::Other,
            locked: false,
            group: None,
            ..example()
        };
        for settings in [example(), small] {
            assert_eq!(Settings::from_json(&settings.to_json()), Ok(settings));
        }
        let old = Settings {
            processor: Processor::default(),
            real_disk: None,
            network: Network::Isolated,
            quality: Quality::Full,
            addresses: None,
            reach: vec![],
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            system: System::Other,
            locked: false,
            group: None,
            ..example()
        };
        let json = String::from_utf8(old.to_json()).unwrap();
        let json = json.replace("\"version\": 19", "\"version\": 1");
        assert!(json.contains("\"version\": 1,") && !json.contains("\"processor\""));
        assert_eq!(Settings::from_json(json.as_bytes()), Ok(old));
    }

    #[test]
    fn only_files_with_something_new_have_a_new_number() {
        for system in [System::MacOs9, System::Other] {
            let settings = Settings {
                system,
                ..example()
            };
            let json = String::from_utf8(settings.to_json()).unwrap();
            assert!(json.contains("\"version\": 19,"), "{json}");
        }
        let new = Settings {
            system: System::MacOsX,
            ..example()
        };
        let json = String::from_utf8(new.to_json()).unwrap();
        assert!(json.contains("\"version\": 21,") && json.contains("\"mac-os-x\""));
        assert_eq!(Settings::from_json(json.as_bytes()), Ok(new.clone()));
        // The names of earlier versions
        for old in ["leopard", "tiger"] {
            let json = json.replace("mac-os-x", old).replace(": 21,", ": 19,");
            assert_eq!(Settings::from_json(json.as_bytes()), Ok(new.clone()));
            assert_eq!(System::from_name(old), Some(System::MacOsX));
        }
        for system in System::ALL {
            assert_eq!(System::from_name(system.name()), Some(system));
        }
        assert_eq!(System::from_name("Leopard"), None);
    }

    #[test]
    fn ports_of_this_computer_are_checked() {
        let reach = |text: &str| text.split(' ').map(|one| one.parse().unwrap()).collect();
        let mut settings = Settings {
            network: Network::Host,
            open_to: None,
            reach: reach("8000 8080:80"),
            ..example()
        };
        assert_eq!(settings.check(), Ok(()));
        let json = settings.to_json();
        assert_eq!(Settings::from_json(&json), Ok(settings.clone()));
        let texts: Vec<_> = settings.reach.iter().map(ToString::to_string).collect();
        assert_eq!(texts, ["8000", "8080:80"]);
        for (list, problem) in [
            ("80 80:81", "uses port 80 twice"),
            ("80:8080", "would reach itself"),
            ("0", "1 to 65535"),
        ] {
            settings.reach = reach(list);
            let error = settings.check().unwrap_err();
            assert!(error.contains(problem), "{error}");
        }
        for text in ["", "80:", "70000", "a", "80:81:82"] {
            assert!(text.parse::<Reach>().is_err(), "{text}");
        }
        // The network at home stays out, and so does this computer elsewhere.
        settings.reach = vec![];
        settings.open_to = example().open_to;
        assert!(settings.check().unwrap_err().contains("only with"));
        settings = example();
        settings.reach = reach("80");
        assert!(settings.check().unwrap_err().contains("network host"));
    }

    #[test]
    fn own_addresses_need_somebody_who_answers() {
        let mut settings = example();
        settings.addresses.as_mut().unwrap().router = Some([192, 168, 51, 1].into());
        assert!(settings.check().unwrap_err().contains("not in the machine"));
        settings = Settings {
            network: Network::None,
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            ..example()
        };
        assert!(settings.check().unwrap_err().contains("own addresses"));
        settings.addresses = None;
        assert!(settings.check().unwrap_err().contains("no quality"));
    }

    #[test]
    fn networks_between_machines_are_checked() {
        let mut settings = Settings {
            network: Network::Between,
            addresses: None,
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            ..example()
        };
        assert!(settings.check().unwrap_err().contains("needs a name"));
        settings.shared_network = Some(SharedNetwork::new("Office"));
        assert_eq!(settings.check(), Ok(()));
        let json = settings.to_json();
        assert_eq!(Settings::from_json(&json), Ok(settings.clone()));
        settings.network = Network::Isolated;
        assert!(settings.check().unwrap_err().contains("only this one"));
        settings.network = Network::Between;
        settings.shared_folder = example().shared_folder;
        assert!(
            settings
                .check()
                .unwrap_err()
                .contains("isolated, nat or host")
        );
        settings.shared_folder = None;
        settings.shared_network.as_mut().unwrap().number = 251;
        assert!(settings.check().unwrap_err().contains("1 to 250"));
        settings.shared_network = Some(SharedNetwork::new(" "));
        assert!(settings.check().is_err());

        let [office, same, other] = ["Office", "OFFICE", "Office 2"].map(SharedNetwork::new);
        assert!(office.is_same(&same) && !office.is_same(&other));
        assert_eq!(office.folder(), same.folder());
        assert_ne!(office.folder(), other.folder());
        // Machines of an older and a newer manager must meet.
        assert_eq!(SharedNetwork::new("a").folder(), "af63dc4c8601ec8c");
    }

    #[test]
    fn other_files_are_refused() {
        let good = String::from_utf8(example().to_json()).unwrap();
        for (old, new, problem) in [
            ("\"version\": 19", "\"version\": 20", "format 20"),
            ("\"version\": 19", "\"version\": 22", "format 22"),
            ("\"version\": 19", "\"version\": 0", "format 0"),
            ("\"place\": 1", "\"place\": 0", "1 to 99"),
            ("\"head-start\": 0", "\"head-start\": 601", "0 to 600"),
            ("\"version\"", "\"Version\"", "no version"),
            ("\"here\": 8080", "\"here\": 1023", "1024 to 65535"),
            ("\"machine\": 80", "\"machine\": 0", "1 to 65535"),
            ("\"nat\"", "\"isolated\"", "need the network nat"),
            (
                "\"shared-folder\": \"",
                "\"shared-folder\": \"./",
                "not a complete path",
            ),
            ("192.168.1.0/24", "8.8.8.0/24", "range of private addresses"),
            (
                "\"memory\"",
                "\"speed\": 3, \"memory\"",
                "unknown field `speed`",
            ),
            ("\"memory\": 512", "\"memory\": 0", "1 to 2048"),
            ("\"memory\": 512", "\"memory\": -1", "invalid value"),
            ("  \"memory\": 512,\n", "", "missing field `memory`"),
            ("\"speakers\"", "\"loud\"", "unknown variant"),
            ("\"7400\"", "\"7410\"", "unknown variant"),
            ("\"growing\"", "\"/etc/passwd\"", "unknown variant"),
            (
                "\"02:12:34:56:78:9a\"",
                "\"03:12:34:56:78:9a\"",
                "network card",
            ),
            (
                "\"02:12:34:56:78:9a\"",
                "\"02:12:34:56:78\"",
                "network card",
            ),
            (
                "\"02:12:34:56:78:9a\"",
                "\"+2:12:34:56:78:9a\"",
                "network card",
            ),
            (
                "\"firmware\": \"",
                "\"firmware\": \"./",
                "not a complete path",
            ),
            ("\n}\n", "\n", "is damaged"),
        ] {
            assert_eq!(good.matches(old).count(), 1, "{old}");
            let error = Settings::from_json(good.replace(old, new).as_bytes()).unwrap_err();
            assert!(error.contains(problem), "{error}");
        }
        assert!(Settings::from_json(b"").is_err());
    }

    #[test]
    fn forwarded_ports_are_checked() {
        for text in ["8080:80", "65535:1"] {
            assert_eq!(text.parse::<Forward>().unwrap().to_string(), text);
        }
        for text in ["", "80", "8080:", "8080:65536", "8080:80:1", "a:1"] {
            assert!(text.parse::<Forward>().is_err(), "{text}");
        }
        let mut settings = example();
        let forward = |here| Forward { here, machine: 22 };
        settings.forwards = vec![forward(2222), forward(2222)];
        assert!(settings.check().unwrap_err().contains("twice"));
        settings.forwards = (2000..2017).map(forward).collect();
        assert!(settings.check().unwrap_err().contains("16"));
        settings.forwards.pop();
        assert_eq!(settings.check(), Ok(()));
        settings.forwards.clear();
        assert!(
            settings
                .check()
                .unwrap_err()
                .contains("nothing can be open")
        );
    }

    #[test]
    fn random_addresses_are_for_one_machine() {
        let addresses: Vec<_> = (0..100).map(|_| MacAddress::random()).collect();
        for (n, address) in addresses.iter().enumerate() {
            assert_eq!(address.0[0] & 3, 2);
            assert!(!addresses[..n].contains(address));
            assert_eq!(MacAddress::try_from(address.to_string()), Ok(*address));
        }
    }

    #[test]
    fn groups_have_an_order() {
        let member = |name: &str, place| Settings {
            name: name.into(),
            group: Some(Group {
                place,
                ..Group::new("Daily")
            }),
            ..example()
        };
        let mut machines = [member("b", 2), member("c", 1), member("A", 2)];
        machines.sort_by_key(Settings::start_order);
        assert_eq!(
            machines.each_ref().map(|m| m.name.as_str()),
            ["c", "A", "b"]
        );
        assert!(machines[0].is_in_group("DAILY") && !machines[0].is_in_group("Dail"));
        assert!(member("a", 100).check().is_err());
        machines[0].group = Some(Group::new(""));
        assert!(machines[0].check().unwrap_err().contains("a group"));
    }

    #[test]
    fn names_are_readable() {
        let named = |name: &str| {
            Settings {
                name: name.into(),
                ..example()
            }
            .check()
        };
        assert_eq!(named("Mac OS 9 / ä"), Ok(()));
        for name in ["", " ", "a ", "a\nb", &"a".repeat(101)] {
            assert!(named(name).is_err(), "{name:?}");
        }
    }
}
