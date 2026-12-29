use std::fmt;

/// Something that is wrong with an image or with the contents of a disk
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    /// Where it is: in the file for a layer, on the disk for its contents
    pub at: u64,
    /// The index of the volume, if it is about one
    pub volume: Option<usize>,
}

/// How bad a finding is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// Data are lost already, or can be if the disk is used as it is.
    Damage,
    /// Only space is lost.
    Waste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tree {
    Catalog,
    Extents,
    Attributes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FindingKind {
    /// An entry of a table leads to a place that is impossible.
    Entry,
    /// A cluster is used for two things.
    ClusterTwice,
    /// Clusters are used, but not marked so.
    ClusterUnprotected,
    /// Clusters are marked as used, but nothing uses them.
    ClusterWasted,

    MapEntry,
    PartitionBeyondEnd,
    PartitionsOverlap,

    VolumeHeader,
    VolumeHeaderCopy,
    VolumeTooLarge,
    /// The number of free blocks in the header is wrong.
    FreeCount,
    /// The number of files or folders in the header is wrong.
    FileCount,
    /// The next new file would get a number that is in use.
    NextNumber,

    /// Blocks belong to two files.
    BlockTwice,
    /// Blocks belong to a file, but are marked as free.
    BlockUnprotected,
    BlockBeyondEnd,
    /// Blocks are marked as used, but belong to nothing.
    BlockWasted,

    TreeHeader(Tree),
    TreeNode(Tree),
    TreeOrder(Tree),
    TreeLinks(Tree),
    /// Which nodes of the tree are in use is marked wrong.
    TreeMap(Tree),
    TreeCount(Tree),

    /// The entry of a file or folder makes no sense.
    FileEntry,
    /// The length of a file does not fit its blocks.
    FileLength,
    /// The way back from the number of a file or folder is missing or wrong.
    Thread,
    ParentMissing,
    /// The number of things in a folder is wrong.
    FolderCount,
    /// Some places of a file are listed, but the file does not exist.
    ExtentsWithoutFile,
}

impl Finding {
    pub fn weight(&self) -> Weight {
        match self.kind {
            FindingKind::ClusterWasted | FindingKind::BlockWasted => Weight::Waste,
            _ => Weight::Damage,
        }
    }
}

impl fmt::Display for Tree {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Catalog => "the list of files",
            Self::Extents => "the list of places",
            Self::Attributes => "the list of attributes",
        })
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        use FindingKind::*;
        match self.kind {
            Entry => write!(f, "a table leads to an impossible place"),
            ClusterTwice => write!(f, "a part of the file is used for two things"),
            ClusterUnprotected => write!(f, "a used part of the file is marked as free"),
            ClusterWasted => write!(f, "a part of the file is not used by anything"),
            MapEntry => write!(f, "the partition map cannot be read"),
            PartitionBeyondEnd => write!(f, "a partition does not fit on the disk"),
            PartitionsOverlap => write!(f, "two partitions overlap"),
            VolumeHeader => write!(f, "the start of the volume makes no sense"),
            VolumeHeaderCopy => write!(f, "the copy of the volume's start is missing or different"),
            VolumeTooLarge => write!(f, "the volume is larger than its partition"),
            FreeCount => write!(f, "the volume's count of free space is wrong"),
            FileCount => write!(f, "the volume's count of files is wrong"),
            NextNumber => write!(f, "a new file would get the number of an old one"),
            BlockTwice => write!(f, "two files use the same space"),
            BlockUnprotected => write!(f, "the space of a file is marked as free"),
            BlockBeyondEnd => write!(f, "a file has space beyond the end of the volume"),
            BlockWasted => write!(f, "space is marked as used, but belongs to no file"),
            TreeHeader(tree) => write!(f, "the start of {tree} makes no sense"),
            TreeNode(tree) => write!(f, "a part of {tree} cannot be read"),
            TreeOrder(tree) => write!(f, "{tree} is in the wrong order"),
            TreeLinks(tree) => write!(f, "parts of {tree} are linked wrongly"),
            TreeMap(tree) => write!(f, "used and free parts of {tree} are marked wrongly"),
            TreeCount(tree) => write!(f, "{tree} has another number of entries than it says"),
            FileEntry => write!(f, "the entry of a file or folder makes no sense"),
            FileLength => write!(f, "the length of a file does not fit its space"),
            Thread => write!(f, "a file or folder cannot be found by its number"),
            ParentMissing => write!(f, "the folder of a file is missing"),
            FolderCount => write!(f, "a folder has another number of things than it says"),
            ExtentsWithoutFile => write!(f, "space is listed for a file that does not exist"),
        }?;
        write!(f, " (at {:#x})", self.at)
    }
}

/// What a check found. The list has the first ones of each weight.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// All of them, also those that the list has no room for
    pub damage: u64,
    pub waste: u64,
}

impl Report {
    /// So many findings of each weight are in the list.
    pub const LIMIT: u64 = 100;

    pub fn add(&mut self, finding: Finding) {
        let count = match finding.weight() {
            Weight::Damage => &mut self.damage,
            Weight::Waste => &mut self.waste,
        };
        *count += 1;
        if *count <= Self::LIMIT {
            self.findings.push(finding);
        }
    }
}
