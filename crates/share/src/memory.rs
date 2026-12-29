//! A shared folder that is not on the host's disk, for tests and trials

use crate::{
    folder::{
        ABOVE_ROOT, Change, Entry, Error, Folder, Id, Info, Kind, OpenPart, Part, ROOT, Result,
        Space,
    },
    names,
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

/// More is not needed for a trial, and a guest must not fill the host's memory.
const MAX_PART: u64 = 64 << 20;
const MAX_NODES: usize = 2000;

struct Node {
    parent: Id,
    name: OsString,
    content: Content,
    finder: [u8; 32],
    created: SystemTime,
    /// Of a folder; a file has it with its data.
    modified: SystemTime,
}

enum Content {
    Folder,
    File {
        data: Shared,
        /// None: nobody can read them.
        resources: Option<Shared>,
    },
}

/// What one part of a file has. Whoever has it open keeps it.
struct Bytes {
    saved: Arc<[u8]>,
    /// What the guest has written, until it has closed or flushed both parts
    written: Option<Vec<u8>>,
    /// The guest has written something since it closed or flushed this part.
    is_unfinished: bool,
    writers: usize,
    modified: SystemTime,
}

type Shared = Arc<Mutex<Bytes>>;

impl Bytes {
    fn now(&self) -> &[u8] {
        self.written.as_deref().unwrap_or(&self.saved)
    }
}

fn shared(bytes: &[u8], modified: SystemTime) -> Shared {
    Arc::new(Mutex::new(Bytes {
        saved: bytes.into(),
        written: None,
        is_unfinished: false,
        writers: 0,
        modified,
    }))
}

fn get(shared: &Shared) -> MutexGuard<'_, Bytes> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct MemoryFolder {
    nodes: BTreeMap<Id, Node>,
    next: u32,
    may_write: bool,
}

impl MemoryFolder {
    pub fn new(name: &str) -> Self {
        let mut folder = Self {
            nodes: BTreeMap::new(),
            next: ROOT.0,
            may_write: false,
        };
        folder.add(ABOVE_ROOT, name.into(), Content::Folder, [0; 32], created());
        // The numbers up to 16 are for the system.
        folder.next = 17;
        folder
    }

    pub fn allow_writing(&mut self) {
        self.may_write = true;
    }

    /// One of each kind that can make trouble
    pub fn sample() -> Self {
        let mut folder = Self::new("Shared");
        folder.add_file(
            ROOT,
            "Read Me.txt",
            b"Hello from vBlub.\r",
            &[],
            b"TEXTttxt",
        );
        folder.add_file(ROOT, "Empty", &[], &[], &[0; 8]);
        folder.add_file(ROOT, "Größe.txt", b"An umlaut\r", &[], b"TEXTttxt");
        let long = "Holiday pictures of the year 2004.txt";
        folder.add_file(ROOT, long, b"A long name\r", &[], b"TEXTttxt");
        folder.add_file(
            ROOT,
            "Two parts",
            b"Data\r",
            &string_resource(),
            b"TEXTttxt",
        );
        folder.add_file(ROOT, "3 MB.bin", &random_bytes(3 << 20), &[], b"BINAhDmp");
        let inner = folder.add_folder(ROOT, "Folder");
        folder.add_file(inner, "Inside.txt", b"Found.\r", &[], b"TEXTttxt");
        let deeper = folder.add_folder(inner, "Deeper");
        folder.add_file(deeper, "Deepest.txt", b"Found, too.\r", &[], b"TEXTttxt");
        folder
    }

    fn add(
        &mut self,
        parent: Id,
        name: OsString,
        content: Content,
        finder: [u8; 32],
        created: SystemTime,
    ) -> Id {
        let id = Id(self.next);
        self.next += 1;
        let node = Node {
            parent,
            name,
            content,
            finder,
            created,
            modified: created + Duration::from_secs(3600),
        };
        self.nodes.insert(id, node);
        id
    }

    pub fn add_folder(&mut self, parent: Id, name: &str) -> Id {
        self.add(parent, name.into(), Content::Folder, [0; 32], created())
    }

    pub fn add_file(
        &mut self,
        parent: Id,
        name: &str,
        data: &[u8],
        resources: &[u8],
        type_and_creator: &[u8; 8],
    ) -> Id {
        let modified = created() + Duration::from_secs(3600);
        let content = Content::File {
            data: shared(data, modified),
            resources: Some(shared(resources, modified)),
        };
        let mut finder = [0; 32];
        finder[..8].copy_from_slice(type_and_creator);
        self.add(parent, name.into(), content, finder, created())
    }

    /// As if somebody deletes it on the host
    pub fn remove(&mut self, id: Id) {
        self.nodes.remove(&id);
    }

    /// Whether one part begins with this, for somebody who looks on the host
    #[cfg(test)]
    pub fn has_saved(&self, id: Id, begin: &[u8]) -> bool {
        let parts = [Part::Data, Part::Resources].into_iter();
        let mut parts = parts.filter_map(|part| self.part(id, part).ok());
        parts.any(|part| get(part).saved.starts_with(begin))
    }

    /// As if the host cannot read them any more
    pub fn damage_resources(&mut self, id: Id) {
        if let Some(Content::File { resources, .. }) =
            self.nodes.get_mut(&id).map(|node| &mut node.content)
        {
            *resources = None;
        }
    }

    fn children(&self, folder: Id) -> impl Iterator<Item = (Id, &Node)> {
        let nodes = self.nodes.iter().map(|(id, node)| (*id, node));
        nodes.filter(move |(_, node)| node.parent == folder)
    }

    /// The names of the guest in a folder
    fn names(&self, folder: Id) -> BTreeMap<Vec<u8>, (Vec<u8>, OsString)> {
        names::for_guest(self.children(folder).map(|(_, node)| node.name.clone()))
    }

    fn node(&self, id: Id) -> Result<&Node> {
        self.nodes.get(&id).ok_or(Error::NotFound)
    }

    /// For everything that writes. The shared folder itself stays as it is.
    fn node_to_change(&mut self, id: Id) -> Result<&mut Node> {
        match self.may_write {
            false => Err(Error::ReadOnly),
            true if id == ROOT => Err(Error::Denied),
            true => self.nodes.get_mut(&id).ok_or(Error::NotFound),
        }
    }

    /// The host's name for a new one. `own` is what may have it already.
    fn new_name(&mut self, folder: Id, name: &[u8], own: Option<Id>) -> Result<OsString> {
        let host = names::for_host(name).ok_or(Error::Denied)?;
        match self.look_up(folder, name) {
            Err(Error::NotFound) => Ok(host),
            Ok(id) if Some(id) == own => Ok(host),
            Ok(_) => Err(Error::Exists),
            Err(error) => Err(error),
        }
    }

    fn touch(&mut self, folder: Id) {
        if let Some(node) = self.nodes.get_mut(&folder) {
            node.modified = SystemTime::now();
        }
    }

    fn part(&self, file: Id, part: Part) -> Result<&Shared> {
        match (&self.node(file)?.content, part) {
            (Content::File { data, .. }, Part::Data) => Ok(data),
            (Content::File { resources, .. }, Part::Resources) => {
                resources.as_ref().ok_or(Error::Broken)
            }
            (Content::Folder, _) => Err(Error::WrongKind),
        }
    }

    fn check_folder(&self, id: Id) -> Result<()> {
        match self.node(id)?.content {
            Content::Folder => Ok(()),
            Content::File { .. } => Err(Error::WrongKind),
        }
    }
}

impl Folder for MemoryFolder {
    fn info(&mut self, id: Id) -> Result<Info> {
        let node = self.node(id)?;
        let name = if id == ROOT {
            names::volume_name(&node.name)
        } else {
            let mut names = self.names(node.parent).into_values();
            let named = names.find(|(_, host)| *host == node.name);
            named.ok_or(Error::NotFound)?.0
        };
        let (kind, modified) = match &node.content {
            Content::Folder => {
                let kind = Kind::Folder {
                    children: Some(self.children(id).count()),
                    finder: node.finder,
                };
                (kind, node.modified)
            }
            Content::File { data, resources } => {
                let length = |part: &Shared| get(part).now().len() as u64;
                let kind = Kind::File {
                    data: length(data),
                    resources: resources.as_ref().map(length),
                    finder: node.finder,
                };
                (kind, get(data).modified)
            }
        };
        Ok(Info {
            id,
            parent: node.parent,
            name,
            kind,
            created: node.created,
            modified,
        })
    }

    fn look_up(&mut self, folder: Id, name: &[u8]) -> Result<Id> {
        self.check_folder(folder)?;
        let names = self.names(folder);
        let (_, host) = names.get(&names::key(name)).ok_or(Error::NotFound)?;
        let host: &OsStr = host;
        let mut children = self.children(folder);
        let found = children.find(|(_, node)| node.name == host);
        Ok(found.ok_or(Error::NotFound)?.0)
    }

    fn list(&mut self, folder: Id) -> Result<Vec<Entry>> {
        self.check_folder(folder)?;
        let entry = |(id, node): (Id, &Node)| Entry {
            id,
            is_folder: matches!(node.content, Content::Folder),
        };
        Ok(self.children(folder).map(entry).collect())
    }

    fn open(&mut self, file: Id, part: Part) -> Result<Box<dyn OpenPart>> {
        let part = self.part(file, part)?.clone();
        Ok(Box::new(Reader(part)))
    }

    fn space(&mut self) -> Result<Space> {
        Ok(Space {
            free: 5 << 30,
            total: 80 << 30,
        })
    }

    fn may_write(&self) -> bool {
        self.may_write
    }

    fn create(&mut self, folder: Id, name: &[u8], is_folder: bool) -> Result<Id> {
        if !self.may_write {
            return Err(Error::ReadOnly);
        }
        let host = self.new_name(folder, name, None)?;
        if self.nodes.len() == MAX_NODES {
            return Err(Error::Full);
        }
        let now = SystemTime::now();
        let content = match is_folder {
            true => Content::Folder,
            false => Content::File {
                data: shared(&[], now),
                resources: Some(shared(&[], now)),
            },
        };
        let id = self.add(folder, host, content, [0; 32], now);
        self.touch(id);
        self.touch(folder);
        Ok(id)
    }

    fn replace(&mut self, file: Id) -> Result<Id> {
        let (parent, host) = {
            let node = self.node_to_change(file)?;
            (node.parent, node.name.clone())
        };
        self.part(file, Part::Data)?;
        // Nothing can go wrong from here on: there is one less, then one more.
        self.nodes.remove(&file);
        let now = SystemTime::now();
        let content = Content::File {
            data: shared(&[], now),
            resources: Some(shared(&[], now)),
        };
        let new = self.add(parent, host, content, [0; 32], now);
        self.touch(new);
        self.touch(parent);
        Ok(new)
    }

    fn delete(&mut self, id: Id) -> Result<()> {
        let parent = self.node_to_change(id)?.parent;
        if self.children(id).next().is_some() {
            return Err(Error::NotEmpty);
        }
        self.nodes.remove(&id);
        self.touch(parent);
        Ok(())
    }

    fn put(&mut self, id: Id, folder: Id, name: Option<&[u8]>) -> Result<()> {
        let old = self.node_to_change(id)?.parent;
        let mut above = folder;
        while above != ABOVE_ROOT {
            if above == id {
                return Err(Error::Nested);
            }
            above = self.node(above)?.parent;
        }
        let host = match name {
            Some(name) => self.new_name(folder, name, Some(id))?,
            // Its name of the host can be longer than the guest knows.
            None => {
                let name = self.info(id)?.name;
                match self.look_up(folder, &name) {
                    Ok(other) if other != id => return Err(Error::Exists),
                    Ok(_) | Err(Error::NotFound) => self.node(id)?.name.clone(),
                    Err(error) => return Err(error),
                }
            }
        };
        let node = self.node_to_change(id)?;
        (node.parent, node.name) = (folder, host);
        self.touch(old);
        self.touch(folder);
        Ok(())
    }

    fn exchange(&mut self, one: Id, other: Id) -> Result<()> {
        for id in [one, other] {
            self.node_to_change(id)?;
            self.part(id, Part::Data)?;
        }
        // Nothing can go wrong from here on.
        let mut taken = self.nodes.remove(&one).ok_or(Error::NotFound)?;
        if let Some(node) = self.nodes.get_mut(&other) {
            std::mem::swap(&mut taken.content, &mut node.content);
        }
        self.nodes.insert(one, taken);
        Ok(())
    }

    fn change(&mut self, id: Id, change: &Change) -> Result<()> {
        let node = self.node_to_change(id)?;
        node.finder = change.finder.unwrap_or(node.finder);
        node.created = change.created.unwrap_or(node.created);
        if let Some(modified) = change.modified {
            match &node.content {
                Content::Folder => node.modified = modified,
                Content::File { data, .. } => get(data).modified = modified,
            }
        }
        Ok(())
    }

    fn open_to_write(&mut self, file: Id, part: Part) -> Result<Box<dyn OpenPart>> {
        self.node_to_change(file)?;
        let shared = self.part(file, part)?.clone();
        get(&shared).writers += 1;
        let data = self.part(file, Part::Data)?.clone();
        let resources = self.part(file, Part::Resources).ok().cloned();
        Ok(Box::new(Writer {
            shared,
            data,
            resources,
        }))
    }
}

/// 1 May 2004, noon
fn created() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_083_412_800)
}

struct Reader(Shared);

impl OpenPart for Reader {
    fn len(&mut self) -> Result<u64> {
        Ok(get(&self.0).now().len() as u64)
    }

    fn read_at(&mut self, offset: u64, room: &mut [u8]) -> Result<usize> {
        let bytes = get(&self.0);
        let bytes = bytes.now();
        let start = usize::try_from(offset).map_or(bytes.len(), |at| at.min(bytes.len()));
        let rest = &bytes[start..];
        let length = rest.len().min(room.len());
        room[..length].copy_from_slice(&rest[..length]);
        Ok(length)
    }
}

struct Writer {
    shared: Shared,
    /// The file has its time there.
    data: Shared,
    resources: Option<Shared>,
}

impl Writer {
    fn write(&mut self, change: impl FnOnce(&mut Vec<u8>)) {
        let bytes = &mut *get(&self.shared);
        change(bytes.written.get_or_insert_with(|| bytes.saved.to_vec()));
        bytes.is_unfinished = true;
    }

    /// Both parts of a file get their new content together, as on a disk.
    fn come(&self) {
        let parts = || {
            [Some(&self.data), self.resources.as_ref()]
                .into_iter()
                .flatten()
        };
        if parts().any(|part| get(part).is_unfinished) {
            return;
        }
        for part in parts() {
            let written = get(part).written.take();
            if let Some(written) = written {
                get(part).saved = written.into();
                get(&self.data).modified = SystemTime::now();
            }
        }
    }
}

impl OpenPart for Writer {
    fn len(&mut self) -> Result<u64> {
        Reader(self.shared.clone()).len()
    }

    fn read_at(&mut self, offset: u64, room: &mut [u8]) -> Result<usize> {
        Reader(self.shared.clone()).read_at(offset, room)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let end = offset.checked_add(data.len() as u64);
        let end = end.filter(|end| *end <= MAX_PART).ok_or(Error::Full)? as usize;
        if !data.is_empty() {
            self.write(|bytes| {
                bytes.resize(bytes.len().max(end), 0);
                bytes[end - data.len()..end].copy_from_slice(data);
            });
        }
        Ok(())
    }

    fn set_len(&mut self, length: u64) -> Result<()> {
        if length > MAX_PART {
            return Err(Error::Full);
        }
        if length != self.len()? {
            self.write(|bytes| bytes.resize(length as usize, 0));
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        get(&self.shared).is_unfinished = false;
        self.come();
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        self.flush()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        {
            let bytes = &mut *get(&self.shared);
            bytes.writers -= 1;
            if bytes.writers == 0 && bytes.is_unfinished {
                (bytes.written, bytes.is_unfinished) = (None, false);
            }
        }
        // The other part can have waited for this one.
        self.come();
    }
}

/// The same ones each time, so that a checksum can be compared (xorshift32)
pub fn random_bytes(length: usize) -> Vec<u8> {
    let mut state = 0x7642_6c75_u32;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    };
    (0..length).map(next).collect()
}

/// A valid resource fork with one string, number 128
fn string_resource() -> Vec<u8> {
    let text = b"A resource";
    let mut data = (text.len() as u32 + 1).to_be_bytes().to_vec();
    data.push(text.len() as u8);
    data.extend(text);
    let map_at = 256 + data.len() as u32;
    let header = [256, map_at, data.len() as u32, 50].map(u32::to_be_bytes);
    let mut fork = header.concat();
    fork.resize(256, 0);
    fork.extend(data);
    // The map: a copy of the header, room for the system, places of the types
    // and of the names, one type less one
    fork.extend(header.concat());
    fork.extend([0; 8]);
    fork.extend([28_u16, 50, 0].map(u16::to_be_bytes).concat());
    // One resource less one, and where the list of them is
    fork.extend(b"STR ");
    fork.extend([0_u16, 10].map(u16::to_be_bytes).concat());
    // Number, no name, place of the data, room for the system
    fork.extend([128_u16, 0xffff].map(u16::to_be_bytes).concat());
    fork.extend([0; 8]);
    fork
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_or_stays() {
        let mut folder = MemoryFolder::sample();
        let file = folder.look_up(ROOT, b"Two parts").unwrap();
        let inner = folder.look_up(ROOT, b"Folder").unwrap();
        assert_eq!(folder.replace(file), Err(Error::ReadOnly));
        folder.allow_writing();
        assert_eq!(folder.replace(inner), Err(Error::WrongKind));
        assert_eq!(folder.replace(ROOT), Err(Error::Denied));
        assert_eq!(folder.look_up(ROOT, b"Two parts"), Ok(file));
        // It needs no room, so a full folder does not matter.
        while folder.nodes.len() < MAX_NODES {
            folder.add_folder(inner, &format!("{}", folder.next));
        }
        assert_eq!(folder.create(ROOT, b"New", false), Err(Error::Full));
        let new = folder.replace(file).unwrap();
        assert_eq!(folder.info(file), Err(Error::NotFound));
        assert_eq!(folder.look_up(ROOT, b"Two parts"), Ok(new));
        let info = folder.info(new).unwrap();
        assert!(matches!(
            info.kind,
            Kind::File {
                data: 0,
                resources: Some(0),
                ..
            }
        ));
    }

    #[test]
    fn the_sample_can_be_read() {
        let mut folder = MemoryFolder::sample();
        let entries = folder.list(ROOT).unwrap();
        assert_eq!(entries.len(), 7);
        for entry in entries {
            let info = folder.info(entry.id).unwrap();
            assert_eq!(info.is_folder(), entry.is_folder);
            assert_eq!(folder.look_up(ROOT, &info.name), Ok(entry.id));
        }
        let file = folder.look_up(ROOT, b"TWO PARTS").unwrap();
        assert_eq!(folder.list(file), Err(Error::WrongKind));
        let mut part = folder.open(file, Part::Resources).unwrap();
        let mut room = [0; 400];
        let length = part.read_at(0, &mut room).unwrap();
        assert_eq!(length as u64, part.len().unwrap());
        // The parts of a resource fork fill it.
        let at = |place| u32::from_be_bytes(room[place..place + 4].try_into().unwrap()) as usize;
        assert_eq!((at(0) + at(8), at(4) + at(12)), (at(4), length));
        assert_eq!(part.read_at(u64::MAX, &mut room), Ok(0));

        folder.remove(file);
        assert_eq!(folder.info(file), Err(Error::NotFound));
        assert!(!part.is_empty().unwrap());
    }
}
