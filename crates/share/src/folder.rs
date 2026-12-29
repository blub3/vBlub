//! What a server needs of a shared folder. No path and no name of the host
//! appears here: files have numbers, and names as the guest sees them.

use std::time::SystemTime;

/// Number of a file or folder. It stays the same as long as the folder is
/// shared, and is not used again for another file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Id(pub u32);

/// The shared folder itself. AFP wants this number.
pub const ROOT: Id = Id(2);
/// What stands above it, where nothing else is
pub const ABOVE_ROOT: Id = Id(1);

/// A file of the Mac has two contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Data,
    Resources,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder {
        /// How many files and folders it has. None: they cannot be shown, and the
        /// guest should say so instead of showing an empty folder.
        children: Option<usize>,
        /// Flags and places for the Finder. Zeros: not known
        finder: [u8; 32],
    },
    File {
        data: u64,
        /// None: it has some, but nobody can read them, and the guest must not take
        /// the file for one without.
        resources: Option<u64>,
        /// The type and the creator, four characters each, then flags and places.
        /// Zeros: not known
        finder: [u8; 32],
    },
}

/// What is known about a file or folder at this moment
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub id: Id,
    pub parent: Id,
    /// In Mac Roman, at most [`crate::names::MAX_NAME`] bytes
    pub name: Vec<u8>,
    pub kind: Kind,
    pub created: SystemTime,
    pub modified: SystemTime,
}

impl Info {
    pub fn is_folder(&self) -> bool {
        matches!(self.kind, Kind::Folder { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: Id,
    pub is_folder: bool,
}

/// Bytes of the disk on which the folder is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// It was never there, it is gone, or something else is in its place.
    NotFound,
    /// It is a file where a folder is needed, or the other way round.
    WrongKind,
    /// The host does not allow it.
    Denied,
    /// Nobody may write here.
    ReadOnly,
    /// Something else has the name.
    Exists,
    /// A folder that still has something in it cannot be deleted.
    NotEmpty,
    /// A folder cannot go into itself.
    Nested,
    /// No room is left, or as much as is allowed was written.
    Full,
    /// The host has a fault.
    Broken,
}

pub type Result<T> = std::result::Result<T, Error>;

/// What to change about a file or folder. None: stays as it is
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub finder: Option<[u8; 32]>,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// A folder that is shared. All functions may take time, so nobody calls them who
/// has the machine wait. Those that write refuse as long as nobody provides them.
///
/// Every number and name can come from the guest. An implementation looks them
/// up in what it has told before, and never makes a name of the host from them.
pub trait Folder: Send {
    /// Asks the host again each time.
    fn info(&mut self, id: Id) -> Result<Info>;

    /// Finds a name in a folder. Capitals make no difference.
    fn look_up(&mut self, folder: Id, name: &[u8]) -> Result<Id>;

    fn list(&mut self, folder: Id) -> Result<Vec<Entry>>;

    /// A file without resources has an empty part for them. If they are there, but
    /// cannot be read, this fails.
    fn open(&mut self, file: Id, part: Part) -> Result<Box<dyn OpenPart>>;

    fn space(&mut self) -> Result<Space>;

    /// Whether the guest may change something
    fn may_write(&self) -> bool {
        false
    }

    /// Makes an empty file or folder. `name` comes from the guest, as in all of these.
    fn create(&mut self, _folder: Id, _name: &[u8], _is_folder: bool) -> Result<Id> {
        Err(Error::ReadOnly)
    }

    /// A new, empty file takes the place and the name of an old one, which goes away
    /// as if it was deleted. If this fails, the old one is still where it was.
    fn replace(&mut self, _file: Id) -> Result<Id> {
        Err(Error::ReadOnly)
    }

    /// Deletes a file or an empty folder.
    fn delete(&mut self, _id: Id) -> Result<()> {
        Err(Error::ReadOnly)
    }

    /// Moves something to a folder, also the one where it is. Without a name it
    /// keeps its own. What is there already is never replaced.
    fn put(&mut self, _id: Id, _folder: Id, _name: Option<&[u8]>) -> Result<()> {
        Err(Error::ReadOnly)
    }

    /// Two files change their contents, both parts and the time of the last change.
    /// Everything else stays. An open part goes with the content.
    fn exchange(&mut self, _one: Id, _other: Id) -> Result<()> {
        Err(Error::ReadOnly)
    }

    fn change(&mut self, _id: Id, _change: &Change) -> Result<()> {
        Err(Error::ReadOnly)
    }

    /// Opens a part for reading and writing. As long as nothing is written, the
    /// file stays the same one. After that, everybody here sees the new content at
    /// once, but it only counts when it is finished ([`OpenPart::finish`]).
    fn open_to_write(&mut self, _file: Id, _part: Part) -> Result<Box<dyn OpenPart>> {
        Err(Error::ReadOnly)
    }
}

/// An open file. It stays the same file, whatever happens to its name.
pub trait OpenPart: Send {
    fn len(&mut self) -> Result<u64>;

    fn is_empty(&mut self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Reads as much as there is room for, or less at the end of the file.
    fn read_at(&mut self, offset: u64, room: &mut [u8]) -> Result<usize>;

    /// Writes all of it, or fails. What is between the end and `offset` becomes zero.
    fn write_at(&mut self, _offset: u64, _data: &[u8]) -> Result<()> {
        Err(Error::ReadOnly)
    }

    fn set_len(&mut self, _length: u64) -> Result<()> {
        Err(Error::ReadOnly)
    }

    /// Gives the file what is written so far. If the other part has unfinished writing,
    /// both come together when that is closed or flushed, too.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    /// Closes it, and gives the file what was written. Without this call nothing
    /// was: then the guest has gone in the middle.
    fn finish(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}
