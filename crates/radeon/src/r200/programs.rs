//! The programs that stand for this chip's fixed ways through both units
//!
//! Whoever draws can see from the address alone that a program is still the same one.
//! That is much faster than hashing it for each draw.

use std::sync::Arc;

use super::{R200, stages};
use crate::draw::DrawError;
use crate::shader::fragment::FragmentProgram;
use crate::shader::vertex::VertexProgram;

/// As many as the renderer compares
const RECENT: usize = 8;

/// The programs of the last draws, the newest first
#[derive(Debug, Default)]
pub(super) struct Programs {
    vertex: Vec<Arc<VertexProgram>>,
    fragment: Vec<(stages::Registers, Arc<FragmentProgram>)>,
}

impl Programs {
    /// The same program at its old address, if it is still here
    pub fn vertex(&mut self, program: VertexProgram) -> Arc<VertexProgram> {
        match self.vertex.iter().position(|old| **old == program) {
            Some(n) => self.vertex[..=n].rotate_right(1),
            None => add(&mut self.vertex, Arc::new(program)),
        }
        self.vertex[0].clone()
    }

    /// What the registers ask for
    pub fn fragment(&mut self, card: &R200) -> Result<Arc<FragmentProgram>, DrawError> {
        let registers = stages::Registers::new(card);
        match self.fragment.iter().position(|(old, _)| *old == registers) {
            Some(n) => self.fragment[..=n].rotate_right(1),
            None => {
                let program = Arc::new(registers.program()?);
                add(&mut self.fragment, (registers, program));
            }
        }
        Ok(self.fragment[0].1.clone())
    }
}

fn add<T>(list: &mut Vec<T>, new: T) {
    list.truncate(RECENT - 1);
    list.insert(0, new);
}
