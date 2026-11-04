//! Formatting and mounting, paths, and what's done to directories and names.

use super::disk::*;
use super::{Config, Error, Info, Lfs, NAME_MAX, Owner, Tortoise, Tracked};
use crate::storage::Flash;

fn name_len(path: &str) -> usize {
    path.find('/').unwrap_or(path.len())
}

fn path_is_last(path: &str) -> bool {
    path[name_len(path)..].trim_start_matches('/').is_empty()
}

fn path_is_dir(path: &str) -> bool {
    name_len(path) != path.len()
}

impl<F: Flash, const CACHE: usize, const LOOKAHEAD: usize, const FILES: usize> Lfs<F, CACHE, LOOKAHEAD, FILES> {
    /// Makes an empty filesystem, and mounts it.
    pub fn format(flash: F, config: &Config) -> Result<Self, (F, Error)> {
        let mut lfs = Self::new(flash, config)?;
        match lfs.format_inner() {
            Ok(()) => Ok(lfs),
            Err(error) => Err((lfs.into_flash(), error)),
        }
    }

    fn format_inner(&mut self) -> Result<(), Error> {
        self.lookahead.fill(0);
        self.look_start = 0;
        self.look_size = (8 * LOOKAHEAD as u32).min(self.bd.block_count);
        self.look_next = 0;
        self.alloc_ckpoint();
        let mut root = self.dir_alloc()?;
        let superblock = self.superblock_bytes();
        self.commit(
            &mut root,
            &[
                Attr::bare(mktag(TYPE_CREATE, 0, 0)),
                Attr::mem(mktag(TYPE_SUPERBLOCK, 0, 8), b"littlefs"),
                Attr::mem(mktag(TYPE_INLINESTRUCT, 0, 24), &superblock),
            ],
            Owner::None,
        )?;
        // Compacted at once, so that nothing older on the flash can be taken for it.
        root.erased = false;
        self.commit(&mut root, &[], Owner::None)?;
        self.root = [BLOCK_NULL; 2];
        self.mount_inner()
    }

    /// Mounts what's on the flash.
    pub fn mount(flash: F, config: &Config) -> Result<Self, (F, Error)> {
        let mut lfs = Self::new(flash, config)?;
        match lfs.mount_inner() {
            Ok(()) => Ok(lfs),
            Err(error) => Err((lfs.into_flash(), error)),
        }
    }

    fn mount_inner(&mut self) -> Result<(), Error> {
        self.gstate = GState::default();
        self.gdisk = GState::default();
        self.gdelta = GState::default();
        self.seed = 0;
        self.root = [BLOCK_NULL; 2];
        let mut dir = MDir::start();
        let mut tortoise = Tortoise::new();
        while !pair_is_null(dir.tail) {
            tortoise.check(&dir)?;
            let tail = dir.tail;
            let tag = self.bd.fetch_match(
                &self.gdisk,
                &mut self.seed,
                &mut dir,
                tail,
                mktag(0x7ff, 0x3ff, 0),
                mktag(TYPE_SUPERBLOCK, 0, 8),
                None,
                &mut |bd, tag, block, off| name_matches(bd, tag, block, off, b"littlefs"),
            );
            let tag = match tag {
                Ok(tag) => tag,
                Err(Error::NoEntry) => 0,
                Err(error) => return Err(error),
            };
            if tag != 0 && !is_delete(tag) {
                self.root = dir.pair;
                let mut superblock = [0; 24];
                self.get(
                    &dir,
                    mktag(0x7ff, 0x3ff, 0),
                    mktag(TYPE_INLINESTRUCT, 0, 24),
                    &mut superblock,
                )?;
                let word = |index: usize| le32(&superblock[index * 4..]);
                let version = word(0);
                let (major, minor) = (version >> 16, version & 0xffff);
                if major != super::DISK_VERSION >> 16 || minor > super::DISK_VERSION & 0xffff {
                    return Err(Error::Unsupported);
                }
                self.prep_superblock(minor < super::DISK_VERSION & 0xffff);
                if word(3) != 0 {
                    if word(3) > NAME_MAX {
                        return Err(Error::Unsupported);
                    }
                    self.name_max = word(3);
                }
                if word(4) != 0 {
                    if word(4) > super::FILE_MAX {
                        return Err(Error::Unsupported);
                    }
                    self.file_max = word(4);
                }
                if word(5) != 0 {
                    if word(5) > super::ATTR_MAX {
                        return Err(Error::Unsupported);
                    }
                    self.attr_max = word(5);
                    self.inline_max = self.inline_max.min(self.attr_max);
                }
                if word(2) != self.bd.block_count || word(1) != self.bd.block_size {
                    return Err(Error::Unsupported);
                }
            }
            let mut gstate = self.gstate;
            self.bd.get_gstate(&dir, &mut gstate)?;
            self.gstate = gstate;
        }
        if pair_is_null(self.root) {
            return Err(Error::Corrupt);
        }
        // An orphan flag on the flash means one, at least.
        self.gstate.tag = self.gstate.tag.wrapping_add(u32::from(!is_valid(self.gstate.tag)));
        self.gdisk = self.gstate;
        self.look_start = self.seed % self.bd.block_count;
        self.alloc_drop();
        Ok(())
    }

    /// Finds what a path names, leaving `path` at its last name and `id` where it is, or would go, in
    /// `dir`. littlefs's `lfs_dir_find`.
    pub(super) fn dir_find(&mut self, dir: &mut MDir, path: &mut &str, id: &mut u16) -> Result<u32, Error> {
        let mut name: &str = path;
        let mut tag = mktag(TYPE_DIR, 0x3ff, 0);
        dir.tail = self.root;
        if name.is_empty() {
            return Err(Error::Invalid);
        }
        'next: loop {
            if type3(tag) == TYPE_DIR {
                name = name.trim_start_matches('/');
            }
            let length = name_len(name);
            if &name[..length] == "." {
                name = &name[length..];
                continue 'next;
            }
            if &name[..length] == ".." {
                return Err(Error::Invalid);
            }
            // A name that a later `..` takes back isn't looked for.
            let mut suffix = &name[length..];
            let mut depth = 1;
            loop {
                suffix = suffix.trim_start_matches('/');
                let size = name_len(suffix);
                if size == 0 {
                    break;
                }
                if &suffix[..size] == "." {
                } else if &suffix[..size] == ".." {
                    depth -= 1;
                    if depth == 0 {
                        name = &suffix[size..];
                        continue 'next;
                    }
                } else {
                    depth += 1;
                }
                suffix = &suffix[size..];
            }
            if name.is_empty() {
                return Ok(tag);
            }
            *path = name;
            if type3(tag) != TYPE_DIR {
                return Err(Error::NotDir);
            }
            if tag_id(tag) != 0x3ff {
                let mut bytes = [0; 8];
                let m = *dir;
                self.get(
                    &m,
                    mktag(0x700, 0x3ff, 0),
                    mktag(TYPE_STRUCT, tag_id(tag), 8),
                    &mut bytes,
                )?;
                dir.tail = pair_from(&bytes);
            }
            let wanted = &name.as_bytes()[..length];
            loop {
                let tail = dir.tail;
                tag = self.bd.fetch_match(
                    &self.gdisk,
                    &mut self.seed,
                    dir,
                    tail,
                    mktag(0x780, 0, 0),
                    mktag(TYPE_NAME, 0, length as u32),
                    Some(id),
                    &mut |bd, tag, block, off| name_matches(bd, tag, block, off, wanted),
                )?;
                if tag != 0 {
                    break;
                }
                if !dir.split {
                    return Err(Error::NoEntry);
                }
            }
            name = &name[length..];
        }
    }

    /// What's known of whatever a path names.
    pub fn stat(&mut self, path: &str) -> Result<Info, Error> {
        let mut dir = MDir::NULL;
        let mut rest = path;
        let mut id = 0;
        let tag = self.dir_find(&mut dir, &mut rest, &mut id)?;
        if rest.contains('/') && type3(tag) != TYPE_DIR {
            return Err(Error::NotDir);
        }
        self.dir_info(&dir, tag_id(tag) as u16)
    }

    fn dir_info(&mut self, dir: &MDir, id: u16) -> Result<Info, Error> {
        let mut info = Info::new();
        if id == 0x3ff {
            info.name[0] = b'/';
            info.name_len = 1;
            info.is_dir = true;
            return Ok(info);
        }
        let mut name = [0; NAME_MAX as usize + 1];
        let tag = self.get(
            dir,
            mktag(0x780, 0x3ff, 0),
            mktag(TYPE_NAME, u32::from(id), self.name_max + 1),
            &mut name[..self.name_max as usize + 1],
        )?;
        let length = (tag_size(tag) as usize).min(NAME_MAX as usize);
        info.name[..length].copy_from_slice(&name[..length]);
        info.name_len = length;
        info.is_dir = type3(tag) == TYPE_DIR;
        let mut ctz = [0; 8];
        let tag = self.get(
            dir,
            mktag(0x700, 0x3ff, 0),
            mktag(TYPE_STRUCT, u32::from(id), 8),
            &mut ctz,
        )?;
        if type3(tag) == TYPE_CTZSTRUCT {
            info.size = le32(&ctz[4..]);
        } else if type3(tag) == TYPE_INLINESTRUCT {
            info.size = tag_size(tag);
        }
        Ok(info)
    }

    /// Hands what's in a directory to `each`, which returns false to stop. `.` and `..` aren't among
    /// it, nor is the superblock.
    pub fn read_dir(&mut self, path: &str, each: &mut dyn FnMut(&Info) -> bool) -> Result<(), Error> {
        let mut dir = MDir::NULL;
        let mut rest = path;
        let mut id = 0;
        let tag = self.dir_find(&mut dir, &mut rest, &mut id)?;
        if type3(tag) != TYPE_DIR {
            return Err(Error::NotDir);
        }
        let pair = if tag_id(tag) == 0x3ff {
            self.root
        } else {
            let mut bytes = [0; 8];
            self.get(
                &dir,
                mktag(0x700, 0x3ff, 0),
                mktag(TYPE_STRUCT, tag_id(tag), 8),
                &mut bytes,
            )?;
            pair_from(&bytes)
        };
        let mut m = MDir::NULL;
        self.fetch(&mut m, pair)?;
        let mut id = 0;
        loop {
            if id == m.count {
                if !m.split {
                    return Ok(());
                }
                let tail = m.tail;
                self.fetch(&mut m, tail)?;
                id = 0;
                continue;
            }
            let info = match self.dir_info(&m, id) {
                Ok(info) => Some(info),
                Err(Error::NoEntry) => None,
                Err(error) => return Err(error),
            };
            id += 1;
            // The superblock's entry has a type of its own, which isn't a name's, so it's never listed.
            if let Some(info) = info
                && !each(&info)
            {
                return Ok(());
            }
        }
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), Error> {
        self.force_consistency()?;
        let mut cwd = MDir::NULL;
        let mut rest = path;
        let mut id = 0;
        match self.dir_find(&mut cwd, &mut rest, &mut id) {
            Err(Error::NoEntry) if path_is_last(rest) => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(Error::Exists),
        }
        let name = &rest[..name_len(rest)];
        if name.len() as u32 > self.name_max {
            return Err(Error::NameTooLong);
        }
        self.alloc_ckpoint();
        let mut dir = self.dir_alloc()?;
        // The new pair goes on the list after the last of the parent's.
        let mut pred = cwd;
        while pred.split {
            let tail = pred.tail;
            self.fetch(&mut pred, tail)?;
        }
        let tail = pair_bytes(pred.tail);
        self.commit(
            &mut dir,
            &[Attr::mem(mktag(TYPE_SOFTTAIL, 0x3ff, 8), &tail)],
            Owner::None,
        )?;
        if cwd.split {
            // The list goes out of step with the tree for a moment, which is an orphan.
            self.prep_orphans(1);
            self.temp = Tracked {
                used: true,
                kind: 0,
                m: cwd,
                id: 0,
            };
            let bytes = pair_bytes(dir.pair);
            let result = self.commit(
                &mut pred,
                &[Attr::mem(mktag(TYPE_SOFTTAIL, 0x3ff, 8), &bytes)],
                Owner::None,
            );
            cwd = self.temp.m;
            self.temp.used = false;
            result?;
            self.prep_orphans(-1);
        }
        let bytes = pair_bytes(dir.pair);
        let id = u32::from(id);
        let attrs = [
            Attr::bare(mktag(TYPE_CREATE, id, 0)),
            Attr::mem(mktag(TYPE_DIR, id, name.len() as u32), name.as_bytes()),
            Attr::mem(mktag(TYPE_DIRSTRUCT, id, 8), &bytes),
            if !cwd.split {
                Attr::mem(mktag(TYPE_SOFTTAIL, 0x3ff, 8), &bytes)
            } else {
                Attr::noop()
            },
        ];
        self.commit(&mut cwd, &attrs, Owner::None)
    }

    /// Removes a file, or a directory that's empty.
    pub fn remove(&mut self, path: &str) -> Result<(), Error> {
        self.force_consistency()?;
        let mut cwd = MDir::NULL;
        let mut rest = path;
        let mut id = 0;
        let tag = self.dir_find(&mut cwd, &mut rest, &mut id)?;
        if tag_id(tag) == 0x3ff {
            return Err(Error::Invalid);
        }
        let mut dir = MDir::NULL;
        let is_dir = type3(tag) == TYPE_DIR;
        if is_dir {
            let mut bytes = [0; 8];
            self.get(
                &cwd,
                mktag(0x700, 0x3ff, 0),
                mktag(TYPE_STRUCT, tag_id(tag), 8),
                &mut bytes,
            )?;
            self.fetch(&mut dir, pair_from(&bytes))?;
            if dir.count > 0 || dir.split {
                return Err(Error::NotEmpty);
            }
            self.prep_orphans(1);
            self.temp = Tracked {
                used: true,
                kind: 0,
                m: dir,
                id: 0,
            };
        }
        let result = self.commit(&mut cwd, &[Attr::bare(mktag(TYPE_DELETE, tag_id(tag), 0))], Owner::None);
        if is_dir {
            dir = self.temp.m;
            self.temp.used = false;
        }
        result?;
        if self.gstate.has_orphans() {
            if !is_dir {
                return Err(Error::Corrupt);
            }
            // Its pair comes off the list too.
            self.prep_orphans(-1);
            self.fs_pred(dir.pair, &mut cwd)?;
            self.drop_dir(&mut cwd, &dir)?;
        }
        Ok(())
    }

    /// Takes `tail` off the list after `dir`, with its share of the global state.
    fn drop_dir(&mut self, dir: &mut MDir, tail: &MDir) -> Result<(), Error> {
        let mut gdelta = self.gdelta;
        self.bd.get_gstate(tail, &mut gdelta)?;
        self.gdelta = gdelta;
        let bytes = pair_bytes(tail.tail);
        self.commit(
            dir,
            &[Attr::mem(mktag(TYPE_TAIL + u32::from(tail.split), 0x3ff, 8), &bytes)],
            Owner::None,
        )
    }

    /// Renames, replacing what's at the new name if it's of the same kind, and an empty directory if
    /// it's one.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), Error> {
        self.force_consistency()?;
        let mut oldcwd = MDir::NULL;
        let mut oldpath = from;
        let mut unused = 0;
        let oldtag = self.dir_find(&mut oldcwd, &mut oldpath, &mut unused)?;
        if tag_id(oldtag) == 0x3ff {
            return Err(Error::Invalid);
        }
        let mut newcwd = MDir::NULL;
        let mut newpath = to;
        let mut newid = 0;
        let prevtag = match self.dir_find(&mut newcwd, &mut newpath, &mut newid) {
            Ok(tag) if tag_id(tag) == 0x3ff => return Err(Error::Invalid),
            Ok(tag) => Some(tag),
            Err(Error::NoEntry) if path_is_last(newpath) => None,
            Err(error) => return Err(error),
        };
        let samepair = pair_overlaps(oldcwd.pair, newcwd.pair);
        let mut newoldid = tag_id(oldtag) as u16;
        let mut prevdir = MDir::NULL;
        let mut tracking = false;
        match prevtag {
            None => {
                if path_is_dir(newpath) && type3(oldtag) != TYPE_DIR {
                    return Err(Error::NotDir);
                }
                if name_len(newpath) as u32 > self.name_max {
                    return Err(Error::NameTooLong);
                }
                if samepair && newid <= newoldid {
                    newoldid += 1;
                }
            }
            Some(prevtag) if type3(prevtag) != type3(oldtag) => {
                return Err(if type3(prevtag) == TYPE_DIR {
                    Error::IsDir
                } else {
                    Error::NotDir
                });
            }
            Some(_) if samepair && newid == newoldid => return Ok(()),
            Some(prevtag) if type3(prevtag) == TYPE_DIR => {
                let mut bytes = [0; 8];
                self.get(
                    &newcwd,
                    mktag(0x700, 0x3ff, 0),
                    mktag(TYPE_STRUCT, u32::from(newid), 8),
                    &mut bytes,
                )?;
                self.fetch(&mut prevdir, pair_from(&bytes))?;
                if prevdir.count > 0 || prevdir.split {
                    return Err(Error::NotEmpty);
                }
                self.prep_orphans(1);
                self.temp = Tracked {
                    used: true,
                    kind: 0,
                    m: prevdir,
                    id: 0,
                };
                tracking = true;
            }
            Some(_) => {}
        }
        if !samepair {
            self.prep_move(u32::from(newoldid), oldcwd.pair);
        }
        let name = &newpath[..name_len(newpath)];
        let newid32 = u32::from(newid);
        let attrs = [
            if prevtag.is_some() {
                Attr::bare(mktag(TYPE_DELETE, newid32, 0))
            } else {
                Attr::noop()
            },
            Attr::bare(mktag(TYPE_CREATE, newid32, 0)),
            Attr::mem(mktag(type3(oldtag), newid32, name.len() as u32), name.as_bytes()),
            Attr::new(mktag(FROM_MOVE, newid32, tag_id(oldtag)), Src::Move(&oldcwd)),
            if samepair {
                Attr::bare(mktag(TYPE_DELETE, u32::from(newoldid), 0))
            } else {
                Attr::noop()
            },
        ];
        let result = self.commit(&mut newcwd, &attrs, Owner::None);
        if let Err(error) = result {
            self.temp.used = false;
            return Err(error);
        }
        if !samepair && self.gstate.has_move() {
            // Now the old entry can go.
            self.prep_move(0x3ff, [0, 0]);
            let result = self.commit(
                &mut oldcwd,
                &[Attr::bare(mktag(TYPE_DELETE, tag_id(oldtag), 0))],
                Owner::None,
            );
            if let Err(error) = result {
                self.temp.used = false;
                return Err(error);
            }
        }
        if tracking {
            prevdir = self.temp.m;
            self.temp.used = false;
        }
        if self.gstate.has_orphans() {
            if !tracking {
                return Err(Error::Corrupt);
            }
            self.prep_orphans(-1);
            self.fs_pred(prevdir.pair, &mut newcwd)?;
            self.drop_dir(&mut newcwd, &prevdir)?;
        }
        Ok(())
    }

    /// Whatever's waiting to be done after a power cut, done now rather than at the first change.
    pub fn make_consistent(&mut self) -> Result<(), Error> {
        self.force_consistency()?;
        let mut delta = GState::default();
        delta.xor(&self.gdisk);
        delta.xor(&self.gstate);
        if !delta.is_zero() {
            let mut root = MDir::NULL;
            self.fetch(&mut root, self.root)?;
            self.commit(&mut root, &[], Owner::None)?;
        }
        Ok(())
    }
}

fn name_matches<F: Flash, const C: usize>(
    bd: &mut Bd<F, C>,
    tag: u32,
    block: u32,
    off: u32,
    name: &[u8],
) -> Result<Cmp, Error> {
    let size = tag_size(tag) as usize;
    let common = name.len().min(size);
    let result = bd.cmp(block, off, &name[..common])?;
    if result != Cmp::Eq {
        return Ok(result);
    }
    if name.len() != size {
        return Ok(if name.len() < size { Cmp::Lt } else { Cmp::Gt });
    }
    Ok(Cmp::Eq)
}
