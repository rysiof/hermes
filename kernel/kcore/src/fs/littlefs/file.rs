//! Files: inline in their directory's pair while they're small, and skip lists of blocks after that.
//! A file's blocks are only ever new ones, so until it's synced, what's on the flash is still the old
//! file, and syncing is the one commit that makes it the new.

use super::disk::*;
use super::{Error, F_DIRTY, F_ERRED, F_INLINE, F_READING, F_WRITING, File, Lfs, OpenFlags, Owner, SeekFrom, Tracked};
use crate::storage::Flash;

const O_READ: u32 = 0x1;
const O_WRITE: u32 = 0x2;
const O_APPEND: u32 = 0x800;

impl<F: Flash, const CACHE: usize, const LOOKAHEAD: usize, const FILES: usize> Lfs<F, CACHE, LOOKAHEAD, FILES> {
    fn slot_of(&self, file: &File) -> Result<usize, Error> {
        let slot = self.slots.get(file.slot).ok_or(Error::BadHandle)?;
        if !slot.track.used || slot.generation != file.generation {
            return Err(Error::BadHandle);
        }
        Ok(file.slot)
    }

    /// Opens a file, creating it if asked to.
    pub fn open(&mut self, path: &str, flags: OpenFlags) -> Result<File, Error> {
        if flags.write {
            self.force_consistency()?;
        }
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.track.used)
            .ok_or(Error::TooManyOpen)?;
        let mut m = MDir::NULL;
        let mut id = 0;
        let mut rest = path;
        let found = self.dir_find(&mut m, &mut rest, &mut id);
        let tag = match found {
            Ok(tag) => Some(tag),
            Err(Error::NoEntry) if path_is_last_name(rest) => None,
            Err(error) => return Err(error),
        };
        let mut open = u32::from(flags.read) | (u32::from(flags.write) << 1);
        if flags.append {
            open |= O_APPEND;
        }
        {
            let slot = &mut self.slots[index];
            slot.generation = slot.generation.wrapping_add(1);
            slot.track = Tracked {
                used: true,
                kind: TYPE_REG,
                m,
                id,
            };
            slot.flags = open;
            slot.pos = 0;
            slot.off = 0;
            slot.cache.zero();
        }
        let file = File {
            slot: index,
            generation: self.slots[index].generation,
        };
        match self.open_found(index, rest, tag, flags) {
            Ok(()) => Ok(file),
            Err(error) => {
                self.slots[index].track.used = false;
                Err(error)
            }
        }
    }

    fn open_found(&mut self, index: usize, rest: &str, tag: Option<u32>, flags: OpenFlags) -> Result<(), Error> {
        let tag = match tag {
            None => {
                if !flags.create || !flags.write {
                    return Err(Error::NoEntry);
                }
                if path_is_dir_name(rest) {
                    return Err(Error::NotDir);
                }
                let name = &rest[..name_len(rest)];
                if name.len() as u32 > self.name_max {
                    return Err(Error::NameTooLong);
                }
                let id = u32::from(self.slots[index].track.id);
                let attrs = [
                    Attr::bare(mktag(TYPE_CREATE, id, 0)),
                    Attr::mem(mktag(TYPE_REG, id, name.len() as u32), name.as_bytes()),
                    Attr::bare(mktag(TYPE_INLINESTRUCT, id, 0)),
                ];
                let mut m = self.slots[index].track.m;
                match self.commit(&mut m, &attrs, Owner::Slot(index)) {
                    Ok(()) => {}
                    Err(Error::NoSpace) => return Err(Error::NameTooLong),
                    Err(error) => return Err(error),
                }
                mktag(TYPE_INLINESTRUCT, 0, 0)
            }
            Some(_) if flags.exclusive && flags.create => return Err(Error::Exists),
            Some(tag) if type3(tag) != TYPE_REG => return Err(Error::IsDir),
            Some(_) if flags.truncate && flags.write => {
                self.slots[index].flags |= F_DIRTY;
                mktag(TYPE_INLINESTRUCT, u32::from(self.slots[index].track.id), 0)
            }
            Some(_) => {
                let m = self.slots[index].track.m;
                let id = u32::from(self.slots[index].track.id);
                let mut bytes = [0; 8];
                let tag = self.get(&m, mktag(0x700, 0x3ff, 0), mktag(TYPE_STRUCT, id, 8), &mut bytes)?;
                let slot = &mut self.slots[index];
                slot.head = le32(&bytes);
                slot.size = le32(&bytes[4..]);
                tag
            }
        };
        if type3(tag) == TYPE_INLINESTRUCT {
            let size = tag_size(tag);
            if size > CACHE as u32 {
                // Bigger than can be held to work on.
                return Err(Error::Unsupported);
            }
            let slot = &mut self.slots[index];
            slot.head = BLOCK_INLINE;
            slot.size = size;
            slot.flags |= F_INLINE;
            slot.cache.block = BLOCK_INLINE;
            slot.cache.off = 0;
            slot.cache.size = CACHE as u32;
            if size > 0 {
                let m = slot.track.m;
                let id = u32::from(slot.track.id);
                let wanted = (CACHE as u32).min(0x3fe);
                self.bd.get(
                    &self.gdisk,
                    &m,
                    mktag(0x700, 0x3ff, 0),
                    mktag(TYPE_STRUCT, id, wanted),
                    &mut self.slots[index].cache.buffer[..wanted as usize],
                )?;
            }
        } else if type3(tag) == TYPE_CTZSTRUCT {
            let slot = &self.slots[index];
            if slot.head >= self.bd.block_count && slot.size > 0 {
                return Err(Error::Corrupt);
            }
        } else {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    /// Saves the file, and lets go of its slot.
    pub fn close(&mut self, file: File) -> Result<(), Error> {
        let index = self.slot_of(&file)?;
        let result = self.sync_slot(index);
        self.slots[index].track.used = false;
        result
    }

    pub fn size(&self, file: &File) -> Result<u32, Error> {
        let index = self.slot_of(file)?;
        Ok(self.slot_size(index))
    }

    fn slot_size(&self, index: usize) -> u32 {
        let slot = &self.slots[index];
        if slot.flags & F_WRITING != 0 {
            slot.pos.max(slot.size)
        } else {
            slot.size
        }
    }

    pub fn position(&self, file: &File) -> Result<u32, Error> {
        Ok(self.slots[self.slot_of(file)?].pos)
    }

    /// Makes what's been written so far the file's contents, as one commit.
    pub fn sync(&mut self, file: &File) -> Result<(), Error> {
        let index = self.slot_of(file)?;
        self.sync_slot(index)
    }

    fn sync_slot(&mut self, index: usize) -> Result<(), Error> {
        if self.slots[index].flags & F_ERRED != 0 {
            // After a failure, nothing about it can be trusted to write.
            return Ok(());
        }
        if let Err(error) = self.flush_slot(index) {
            self.slots[index].flags |= F_ERRED;
            return Err(error);
        }
        let slot = &self.slots[index];
        if slot.flags & F_DIRTY != 0 && !pair_is_null(slot.track.m.pair) {
            if slot.flags & F_INLINE == 0 {
                // Data first, then what points to it.
                self.bd.rcache.drop_contents();
                self.bd.flush(Through::Shared)?;
            }
            let slot = &self.slots[index];
            let id = u32::from(slot.track.id);
            let mut ctz = [0; 8];
            let mut inline = [0; CACHE];
            let attr = if slot.flags & F_INLINE != 0 {
                inline[..slot.size as usize].copy_from_slice(&slot.cache.buffer[..slot.size as usize]);
                Attr::mem(mktag(TYPE_INLINESTRUCT, id, slot.size), &inline[..slot.size as usize])
            } else {
                ctz[..4].copy_from_slice(&slot.head.to_le_bytes());
                ctz[4..].copy_from_slice(&slot.size.to_le_bytes());
                Attr::mem(mktag(TYPE_CTZSTRUCT, id, 8), &ctz)
            };
            let mut m = slot.track.m;
            if let Err(error) = self.commit(&mut m, &[attr], Owner::Slot(index)) {
                self.slots[index].flags |= F_ERRED;
                return Err(error);
            }
            self.slots[index].flags &= !F_DIRTY;
        }
        Ok(())
    }

    /// Finishes off what's being written: the rest of the old file copied after it, and the last
    /// block written out. littlefs's `lfs_file_flush`.
    fn flush_slot(&mut self, index: usize) -> Result<(), Error> {
        if self.slots[index].flags & F_READING != 0 {
            if self.slots[index].flags & F_INLINE == 0 {
                self.slots[index].cache.drop_contents();
            }
            self.slots[index].flags &= !F_READING;
        }
        if self.slots[index].flags & F_WRITING == 0 {
            return Ok(());
        }
        let pos = self.slots[index].pos;
        if self.slots[index].flags & F_INLINE == 0 {
            // What's after the end of this write, from the old file.
            let (head, size) = (self.slots[index].head, self.slots[index].size);
            let mut reader = Reader {
                head,
                size,
                pos: self.slots[index].pos,
                block: BLOCK_NULL,
                off: 0,
                started: false,
            };
            self.bd.rcache.drop_contents();
            let mut chunk = [0; 16];
            while self.slots[index].pos < size {
                let want = ((size - self.slots[index].pos) as usize).min(chunk.len());
                let got = self.reader_read(&mut reader, &mut chunk[..want])?;
                self.flushed_write(index, &chunk[..got])?;
                self.bd.rcache.drop_contents();
            }
            self.bd.rcache.drop_contents();
            let slot = &mut self.slots[index];
            self.bd.flush(Through::File(&mut slot.cache))?;
        } else {
            let slot = &mut self.slots[index];
            slot.pos = slot.pos.max(slot.size);
        }
        let slot = &mut self.slots[index];
        slot.head = slot.block;
        slot.size = slot.pos;
        slot.flags &= !F_WRITING;
        slot.flags |= F_DIRTY;
        slot.pos = pos;
        Ok(())
    }

    /// Reads from the old version of a file, through the shared read cache.
    fn reader_read(&mut self, reader: &mut Reader, out: &mut [u8]) -> Result<usize, Error> {
        if reader.pos >= reader.size {
            return Ok(0);
        }
        let size = out.len().min((reader.size - reader.pos) as usize);
        let mut done = 0;
        while done < size {
            if !reader.started || reader.off == self.bd.block_size {
                let (block, off) = self.ctz_find(None, reader.head, reader.size, reader.pos)?;
                reader.block = block;
                reader.off = off;
                reader.started = true;
            }
            let diff = (size - done).min((self.bd.block_size - reader.off) as usize);
            self.bd.read(reader.block, reader.off, &mut out[done..done + diff])?;
            reader.pos += diff as u32;
            reader.off += diff as u32;
            done += diff;
        }
        Ok(size)
    }

    /// Reads from where the file is.
    pub fn read(&mut self, file: &File, out: &mut [u8]) -> Result<usize, Error> {
        let index = self.slot_of(file)?;
        if self.slots[index].flags & O_READ == 0 {
            return Err(Error::BadHandle);
        }
        if self.slots[index].flags & F_WRITING != 0 {
            self.flush_slot(index)?;
        }
        let slot = &self.slots[index];
        if slot.pos >= slot.size {
            return Ok(0);
        }
        let size = out.len().min((slot.size - slot.pos) as usize);
        let mut done = 0;
        while done < size {
            let slot = &self.slots[index];
            if slot.flags & F_READING == 0 || slot.off == self.bd.block_size {
                if slot.flags & F_INLINE == 0 {
                    let (head, total, pos) = (slot.head, slot.size, slot.pos);
                    let (block, off) = self.ctz_find(Some(index), head, total, pos)?;
                    self.slots[index].block = block;
                    self.slots[index].off = off;
                } else {
                    let slot = &mut self.slots[index];
                    slot.block = BLOCK_INLINE;
                    slot.off = slot.pos;
                }
                self.slots[index].flags |= F_READING;
            }
            let slot = &self.slots[index];
            let diff = (size - done).min((self.bd.block_size - slot.off) as usize);
            if slot.flags & F_INLINE != 0 {
                let at = slot.off as usize;
                out[done..done + diff].copy_from_slice(&slot.cache.buffer[at..at + diff]);
            } else {
                let (block, off) = (slot.block, slot.off);
                self.file_read_block(index, block, off, &mut out[done..done + diff])?;
            }
            let slot = &mut self.slots[index];
            slot.pos += diff as u32;
            slot.off += diff as u32;
            done += diff;
        }
        Ok(size)
    }

    /// Reads a file's block through its own cache, which keeps what it read last.
    fn file_read_block(&mut self, index: usize, block: u32, off: u32, out: &mut [u8]) -> Result<(), Error> {
        let mut done = 0;
        let mut off = off;
        while done < out.len() {
            let cache = &self.slots[index].cache;
            if cache.block == block && off >= cache.off && off < cache.off + cache.size {
                let at = (off - cache.off) as usize;
                let diff = (out.len() - done).min(cache.size as usize - at);
                out[done..done + diff].copy_from_slice(&cache.buffer[at..at + diff]);
                done += diff;
                off += diff as u32;
                continue;
            }
            let size = (CACHE as u32).min(self.bd.block_size - off);
            let slot = &mut self.slots[index];
            self.bd.read(block, off, &mut slot.cache.buffer[..size as usize])?;
            slot.cache.block = block;
            slot.cache.off = off;
            slot.cache.size = size;
        }
        Ok(())
    }

    /// Writes at where the file is, or at its end if it was opened to append.
    pub fn write(&mut self, file: &File, data: &[u8]) -> Result<usize, Error> {
        let index = self.slot_of(file)?;
        if self.slots[index].flags & O_WRITE == 0 {
            return Err(Error::BadHandle);
        }
        if self.slots[index].flags & F_READING != 0 {
            self.flush_slot(index)?;
        }
        let slot = &mut self.slots[index];
        if slot.flags & O_APPEND != 0 && slot.pos < slot.size {
            slot.pos = slot.size;
        }
        if u64::from(slot.pos) + data.len() as u64 > u64::from(self.file_max) {
            return Err(Error::TooBig);
        }
        if slot.flags & F_WRITING == 0 && slot.pos > slot.size {
            // A gap, which reads as zeros.
            let pos = slot.pos;
            slot.pos = slot.size;
            while self.slots[index].pos < pos {
                let gap = ((pos - self.slots[index].pos) as usize).min(16);
                self.flushed_write(index, &[0; 16][..gap])?;
            }
        }
        self.flushed_write(index, data)?;
        self.slots[index].flags &= !F_ERRED;
        Ok(data.len())
    }

    fn flushed_write(&mut self, index: usize, data: &[u8]) -> Result<(), Error> {
        let slot = &self.slots[index];
        if slot.flags & F_INLINE != 0 && (slot.pos + data.len() as u32).max(slot.size) > self.inline_max {
            // It doesn't fit in its pair any more.
            if let Err(error) = self.outline(index) {
                self.slots[index].flags |= F_ERRED;
                return Err(error);
            }
        }
        let mut done = 0;
        while done < data.len() {
            let slot = &self.slots[index];
            if slot.flags & F_WRITING == 0 || slot.off == self.bd.block_size {
                if slot.flags & F_INLINE == 0 {
                    if slot.flags & F_WRITING == 0 && slot.pos > 0 {
                        let (head, size, pos) = (slot.head, slot.size, slot.pos);
                        match self.ctz_find(Some(index), head, size, pos - 1) {
                            Ok((block, _)) => self.slots[index].block = block,
                            Err(error) => {
                                self.slots[index].flags |= F_ERRED;
                                return Err(error);
                            }
                        }
                        self.slots[index].cache.zero();
                    }
                    self.alloc_ckpoint();
                    let (block, pos) = (self.slots[index].block, self.slots[index].pos);
                    match self.ctz_extend(index, block, pos) {
                        Ok((block, off)) => {
                            self.slots[index].block = block;
                            self.slots[index].off = off;
                        }
                        Err(error) => {
                            self.slots[index].flags |= F_ERRED;
                            return Err(error);
                        }
                    }
                } else {
                    let slot = &mut self.slots[index];
                    slot.block = BLOCK_INLINE;
                    slot.off = slot.pos;
                }
                self.slots[index].flags |= F_WRITING;
            }
            let slot = &mut self.slots[index];
            let diff = (data.len() - done).min((self.bd.block_size - slot.off) as usize);
            let (block, off) = (slot.block, slot.off);
            if let Err(error) = self
                .bd
                .prog(Through::File(&mut slot.cache), block, off, &data[done..done + diff])
            {
                slot.flags |= F_ERRED;
                return Err(error);
            }
            slot.pos += diff as u32;
            slot.off += diff as u32;
            done += diff;
            self.alloc_ckpoint();
        }
        Ok(())
    }

    /// Takes a new block for the file to go on in after `head`, which holds `size` bytes of it. littlefs's
    /// `lfs_ctz_extend`.
    fn ctz_extend(&mut self, index: usize, head: u32, size: u32) -> Result<(u32, u32), Error> {
        let nblock = self.alloc()?;
        self.bd.erase(nblock)?;
        if size == 0 {
            return Ok((nblock, 0));
        }
        let mut noff = size - 1;
        let mut ctz_index = self.ctz_index(&mut noff);
        noff += 1;
        if noff != self.bd.block_size {
            // The last block isn't full: it's copied, as it can't be added to.
            let mut chunk = [0; 16];
            let mut at = 0;
            while at < noff {
                let diff = (noff - at).min(16) as usize;
                self.bd.read(head, at, &mut chunk[..diff])?;
                let slot = &mut self.slots[index];
                self.bd
                    .prog(Through::File(&mut slot.cache), nblock, at, &chunk[..diff])?;
                at += diff as u32;
            }
            return Ok((nblock, noff));
        }
        ctz_index += 1;
        let skips = ctz_index.trailing_zeros() + 1;
        let mut nhead = head;
        for i in 0..skips {
            let slot = &mut self.slots[index];
            self.bd
                .prog(Through::File(&mut slot.cache), nblock, 4 * i, &nhead.to_le_bytes())?;
            if i != skips - 1 {
                let mut bytes = [0; 4];
                self.bd.read(nhead, 4 * i, &mut bytes)?;
                nhead = u32::from_le_bytes(bytes);
                if nhead >= self.bd.block_count {
                    return Err(Error::Corrupt);
                }
            }
        }
        Ok((nblock, 4 * skips))
    }

    /// Moves what's been written of the file's current block to a new one. littlefs's `lfs_file_relocate`.
    fn relocate(&mut self, index: usize) -> Result<(), Error> {
        let nblock = self.alloc()?;
        self.bd.erase(nblock)?;
        let off = self.slots[index].off;
        let mut chunk = [0; 16];
        let mut at = 0;
        while at < off {
            let diff = (off - at).min(16) as usize;
            let slot = &self.slots[index];
            if slot.flags & F_INLINE != 0 {
                chunk[..diff].copy_from_slice(&slot.cache.buffer[at as usize..at as usize + diff]);
            } else {
                let block = slot.block;
                self.bd
                    .read_with(Some(&self.slots[index].cache), block, at, &mut chunk[..diff])?;
            }
            self.bd.prog(Through::Shared, nblock, at, &chunk[..diff])?;
            at += diff as u32;
        }
        let slot = &mut self.slots[index];
        slot.cache.buffer.copy_from_slice(&self.bd.pcache.buffer);
        slot.cache.block = self.bd.pcache.block;
        slot.cache.off = self.bd.pcache.off;
        slot.cache.size = self.bd.pcache.size;
        self.bd.pcache.zero();
        slot.block = nblock;
        slot.flags |= F_WRITING;
        Ok(())
    }

    fn outline(&mut self, index: usize) -> Result<(), Error> {
        self.slots[index].off = self.slots[index].pos;
        self.alloc_ckpoint();
        self.relocate(index)?;
        self.slots[index].flags &= !F_INLINE;
        Ok(())
    }

    pub fn seek(&mut self, file: &File, to: SeekFrom) -> Result<u32, Error> {
        let index = self.slot_of(file)?;
        let pos = i64::from(self.slots[index].pos);
        let npos = match to {
            SeekFrom::Start(at) => i64::from(at),
            SeekFrom::Current(by) => pos + by,
            SeekFrom::End(by) => i64::from(self.slot_size(index)) + by,
        };
        if npos < 0 || npos > i64::from(self.file_max) {
            return Err(Error::Invalid);
        }
        let npos = npos as u32;
        if self.slots[index].pos == npos {
            return Ok(npos);
        }
        self.flush_slot(index)?;
        self.slots[index].pos = npos;
        Ok(npos)
    }

    /// Makes the file this long, cutting it short or adding zeros.
    pub fn truncate(&mut self, file: &File, size: u32) -> Result<(), Error> {
        let index = self.slot_of(file)?;
        if self.slots[index].flags & O_WRITE == 0 {
            return Err(Error::BadHandle);
        }
        if size > self.file_max {
            return Err(Error::Invalid);
        }
        let pos = self.slots[index].pos;
        let old = self.slot_size(index);
        if size < old {
            if size <= self.inline_max {
                // Back into its pair.
                self.seek(file, SeekFrom::Start(0))?;
                let mut data = [0; CACHE];
                let mut done = 0;
                while done < size as usize {
                    let got = self.read(file, &mut data[done..size as usize])?;
                    if got == 0 {
                        return Err(Error::Corrupt);
                    }
                    done += got;
                }
                let slot = &mut self.slots[index];
                slot.head = BLOCK_INLINE;
                slot.size = size;
                slot.flags |= F_DIRTY | F_READING | F_INLINE;
                slot.cache.block = BLOCK_INLINE;
                slot.cache.off = 0;
                slot.cache.size = CACHE as u32;
                slot.cache.buffer[..size as usize].copy_from_slice(&data[..size as usize]);
            } else {
                self.flush_slot(index)?;
                let (head, total) = (self.slots[index].head, self.slots[index].size);
                let (block, _) = self.ctz_find(Some(index), head, total, size - 1)?;
                let slot = &mut self.slots[index];
                slot.block = block;
                slot.pos = size;
                slot.head = block;
                slot.size = size;
                slot.flags |= F_DIRTY | F_READING;
                // Where reading had got to doesn't hold for the new end.
                slot.off = self.bd.block_size;
            }
        } else if size > old {
            self.seek(file, SeekFrom::End(0))?;
            while self.slots[index].pos < size {
                let gap = ((size - self.slots[index].pos) as usize).min(16);
                self.write(file, &[0; 16][..gap])?;
            }
        }
        self.seek(file, SeekFrom::Start(pos))?;
        Ok(())
    }
}

/// Where a read of a file's last synced version has got to.
struct Reader {
    head: u32,
    size: u32,
    pos: u32,
    block: u32,
    off: u32,
    started: bool,
}

fn name_len(path: &str) -> usize {
    path.find('/').unwrap_or(path.len())
}

fn path_is_last_name(path: &str) -> bool {
    path[name_len(path)..].trim_start_matches('/').is_empty()
}

fn path_is_dir_name(path: &str) -> bool {
    name_len(path) != path.len()
}
