//! The simulator is one host process, so nothing can be enforced. Domains still decide what
//! system calls accept, so all logic above this runs, but a stray access goes unnoticed.

use super::{MemError, MemProtect, Region};

pub struct SimProtection;

impl MemProtect for SimProtection {
    fn init() {}

    fn update_domain(_domain: u16, _regions: &[Region]) -> Result<(), MemError> {
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, _regions: &[Region]) {}

    fn deactivate() {}

    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
