//! Changing metadata pairs: appending a commit, compacting into the other block when one is full,
//! splitting a pair in two when even that won't fit, moving a pair that's been erased too often, and
//! then everything that has to follow so that the rest of the filesystem points the right way. And
//! putting things right after the power went in the middle of any of that.

use super::disk::*;
use super::{Error, Lfs, Owner, State, Tortoise, Tracked};
use crate::storage::Flash;

impl<F: Flash, const CACHE: usize, const LOOKAHEAD: usize, const FILES: usize> Lfs<F, CACHE, LOOKAHEAD, FILES> {
    pub(super) fn fetch(&mut self, dir: &mut MDir, pair: [u32; 2]) -> Result<(), Error> {
        self.bd.fetch(&self.gdisk, &mut self.seed, dir, pair)
    }

    pub(super) fn get(&mut self, dir: &MDir, gmask: u32, gtag: u32, out: &mut [u8]) -> Result<u32, Error> {
        self.bd.get(&self.gdisk, dir, gmask, gtag, out)
    }

    pub(super) fn dir_alloc(&mut self) -> Result<MDir, Error> {
        let mut dir = MDir::NULL;
        // Backwards, so that block 1 is written first.
        dir.pair[1] = self.alloc()?;
        dir.pair[0] = self.alloc()?;
        // Whatever revision is there, carried on from, so as not to go backwards.
        dir.rev = match self.bd.read_u32(dir.pair[0], 0) {
            Ok(rev) => rev,
            Err(Error::Corrupt) => 0,
            Err(error) => return Err(error),
        };
        if self.block_cycles > 0 {
            // Rounded up as littlefs does, where erased flash's all-ones wraps round to 0.
            let modulus = ((self.block_cycles as u32) + 1) | 1;
            dir.rev = dir.rev.wrapping_add(modulus - 1) / modulus * modulus;
        }
        dir.off = 4;
        dir.etag = 0xffff_ffff;
        Ok(dir)
    }

    fn needs_relocation(&self, dir: &MDir) -> bool {
        self.block_cycles > 0
            && dir
                .rev
                .wrapping_add(1)
                .is_multiple_of(((self.block_cycles as u32) + 1) | 1)
    }

    /// Writes out what's live of `source`'s ids `begin..end`, and `attrs`, into the other block of
    /// `dir`, or into a new pair if it's been erased too often. littlefs's `lfs_dir_compact`.
    fn compact(
        &mut self,
        dir: &mut MDir,
        attrs: &[Attr<'_>],
        source: &MDir,
        begin: u16,
        end: u16,
    ) -> Result<State, Error> {
        let mut relocated = false;
        let tired = self.needs_relocation(dir);
        dir.rev = dir.rev.wrapping_add(1);
        if tired && !pair_overlaps(dir.pair, [0, 1]) {
            // Written too often: a fresh block instead of this pair's other one, if there is one.
            match self.alloc() {
                Ok(block) => {
                    relocated = true;
                    self.relocations += 1;
                    dir.pair[1] = block;
                }
                Err(Error::NoSpace) => {}
                Err(error) => return Err(error),
            }
        }
        let end_off = self.bd.block_size - 8;
        let mut commit = Commit {
            block: dir.pair[1],
            off: 0,
            ptag: 0xffff_ffff,
            crc: 0xffff_ffff,
            begin: 0,
            end: end_off,
        };
        self.bd.erase(dir.pair[1])?;
        self.bd.commit_prog(&mut commit, &dir.rev.to_le_bytes())?;
        let bd = &mut self.bd;
        bd.traverse(
            source,
            0,
            0xffff_ffff,
            attrs,
            mktag(0x400, 0x3ff, 0),
            mktag(TYPE_NAME, 0, 0),
            u32::from(begin),
            u32::from(end),
            -i32::from(begin),
            false,
            &mut |bd, tag, src| {
                bd.commit_attr(&mut commit, tag, src)?;
                Ok(false)
            },
        )?;
        if !pair_is_null(dir.tail) {
            let tail = pair_bytes(dir.tail);
            self.bd.commit_attr(
                &mut commit,
                mktag(TYPE_TAIL + u32::from(dir.split), 0x3ff, 8),
                &Src::Mem(&tail),
            )?;
        }
        let mut delta = GState::default();
        if !relocated {
            delta.xor(&self.gdisk);
            delta.xor(&self.gstate);
        }
        delta.xor(&self.gdelta);
        delta.tag &= !mktag(0, 0, 0x3ff);
        self.bd.get_gstate(dir, &mut delta)?;
        if !delta.is_zero() {
            let bytes = delta.bytes();
            self.bd
                .commit_attr(&mut commit, mktag(TYPE_MOVESTATE, 0x3ff, 12), &Src::Mem(&bytes))?;
        }
        self.bd.commit_crc(&mut commit)?;
        dir.pair.swap(0, 1);
        dir.count = end - begin;
        dir.off = commit.off;
        dir.etag = commit.ptag;
        dir.erased = true;
        self.gdelta = GState::default();
        if !relocated {
            self.gdisk = self.gstate;
        }
        Ok(if relocated { State::Relocated } else { State::Done })
    }

    /// Moves ids `split..end` of `source` into a new pair after `dir`.
    fn split(&mut self, dir: &mut MDir, attrs: &[Attr<'_>], source: &MDir, split: u16, end: u16) -> Result<(), Error> {
        let mut tail = self.dir_alloc()?;
        tail.split = dir.split;
        tail.tail = dir.tail;
        self.compact(&mut tail, attrs, source, split, end)?;
        dir.tail = tail.pair;
        dir.split = true;
        if pair_overlaps(dir.pair, self.root) && split == 0 {
            self.root = tail.pair;
        }
        Ok(())
    }

    fn splitting_compact(
        &mut self,
        dir: &mut MDir,
        attrs: &[Attr<'_>],
        source: &MDir,
        begin: u16,
        mut end: u16,
    ) -> Result<State, Error> {
        loop {
            // Halving what's kept here until it fits, with room for a tail, global state, a deletion
            // and a CRC, and no more than half a block, so that it isn't straight back here.
            let mut split = begin;
            while end - split > 1 {
                let mut size = 0;
                self.bd.traverse(
                    source,
                    0,
                    0xffff_ffff,
                    attrs,
                    mktag(0x400, 0x3ff, 0),
                    mktag(TYPE_NAME, 0, 0),
                    u32::from(split),
                    u32::from(end),
                    -i32::from(split),
                    false,
                    &mut |_, tag, _| {
                        size += dsize(tag);
                        Ok(false)
                    },
                )?;
                let most = (self.bd.block_size - 40).min((self.bd.block_size / 2).next_multiple_of(self.bd.prog_size));
                if end - split < 0xff && size <= most {
                    break;
                }
                split += (end - split) / 2;
            }
            if split == begin {
                break;
            }
            match self.split(dir, attrs, source, split, end) {
                Ok(()) => end = split,
                // Then it'll have to do with less room.
                Err(Error::NoSpace) => break,
                Err(error) => return Err(error),
            }
        }
        if self.needs_relocation(dir) && pair_overlaps(dir.pair, [0, 1]) {
            // The superblock is written too often, and can't move: a new pair can take the root's
            // entries from it, while there's room to spare.
            let size = self.fs_size()?;
            if self.bd.block_count - size > self.bd.block_count / 8 {
                match self.split(dir, attrs, source, begin, end) {
                    Ok(()) => end = 1,
                    Err(Error::NoSpace) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        self.compact(dir, attrs, source, begin, end)
    }

    /// Commits `attrs` to `dir`, by appending if it can, and by compacting if not. littlefs's
    /// `lfs_dir_relocatingcommit`.
    fn relocating_commit(
        &mut self,
        dir: &mut MDir,
        pair: [u32; 2],
        attrs: &[Attr<'_>],
        pdir: &mut MDir,
        owner: Owner,
    ) -> Result<State, Error> {
        let mut state = State::Done;
        let mut has_delete = false;
        for attr in attrs {
            if type3(attr.tag) == TYPE_CREATE {
                dir.count += 1;
            } else if type3(attr.tag) == TYPE_DELETE {
                if dir.count == 0 {
                    return Err(Error::Corrupt);
                }
                dir.count -= 1;
                has_delete = true;
            } else if type1(attr.tag) == TYPE_TAIL {
                if let Src::Mem(bytes) = attr.src {
                    dir.tail = pair_from(bytes);
                }
                dir.split = chunk(attr.tag) & 1 != 0;
            }
        }
        let mut done = false;
        if has_delete && dir.count == 0 {
            match self.fs_pred(dir.pair, pdir) {
                Ok(()) => {
                    if pdir.split {
                        state = State::Dropped;
                        done = true;
                    }
                }
                Err(Error::NoEntry) => {}
                Err(error) => return Err(error),
            }
        }
        if !done && dir.erased && dir.count < 0xff {
            match self.append(dir, attrs) {
                Ok(()) => done = true,
                Err(Error::NoSpace | Error::Corrupt) => {}
                Err(error) => return Err(error),
            }
        }
        if !done {
            self.bd.pcache.drop_contents();
            let source = *dir;
            state = self.splitting_compact(dir, attrs, &source, 0, dir.count)?;
        }
        self.fix_tracked(pair, dir, attrs, owner)?;
        Ok(state)
    }

    fn append(&mut self, dir: &mut MDir, attrs: &[Attr<'_>]) -> Result<(), Error> {
        let mut commit = Commit {
            block: dir.pair[0],
            off: dir.off,
            ptag: dir.etag,
            crc: 0xffff_ffff,
            begin: dir.off,
            end: self.bd.block_size - 8,
        };
        let result = (|| {
            let bd = &mut self.bd;
            bd.traverse(
                dir,
                dir.off,
                dir.etag,
                attrs,
                0,
                0,
                0,
                0,
                0,
                false,
                &mut |bd, tag, src| {
                    bd.commit_attr(&mut commit, tag, src)?;
                    Ok(false)
                },
            )?;
            let mut delta = GState::default();
            delta.xor(&self.gstate);
            delta.xor(&self.gdisk);
            delta.xor(&self.gdelta);
            delta.tag &= !mktag(0, 0, 0x3ff);
            if !delta.is_zero() {
                self.bd.get_gstate(dir, &mut delta)?;
                let bytes = delta.bytes();
                self.bd
                    .commit_attr(&mut commit, mktag(TYPE_MOVESTATE, 0x3ff, 12), &Src::Mem(&bytes))?;
            }
            self.bd.commit_crc(&mut commit)
        })();
        if result.is_err() {
            // Whatever went down can't be appended to: the next commit compacts.
            dir.erased = false;
            self.bd.pcache.drop_contents();
            return result;
        }
        dir.off = commit.off;
        dir.etag = commit.ptag;
        self.gdisk = self.gstate;
        self.gdelta = GState::default();
        Ok(())
    }

    /// Brings everything holding on to a pair up to date after a commit to it. littlefs's `fixmlist`.
    fn fix_tracked(&mut self, oldpair: [u32; 2], dir: &MDir, attrs: &[Attr<'_>], owner: Owner) -> Result<(), Error> {
        for index in 0..=FILES {
            let this = if index == FILES {
                Owner::Temp
            } else {
                Owner::Slot(index)
            };
            let track = self.tracked(this);
            if !track.used || !pair_overlaps(track.m.pair, oldpair) {
                continue;
            }
            track.m = *dir;
            if this != owner {
                for attr in attrs {
                    let id = tag_id(attr.tag) as u16;
                    if type3(attr.tag) == TYPE_DELETE && track.id == id && track.kind != TYPE_DIR {
                        track.m.pair = [BLOCK_NULL; 2];
                    } else if type3(attr.tag) == TYPE_DELETE && track.id > id {
                        track.id -= 1;
                    } else if type3(attr.tag) == TYPE_CREATE && track.id >= id {
                        track.id += 1;
                    }
                }
            }
            while self.tracked(this).id >= self.tracked(this).m.count && self.tracked(this).m.split {
                // It's in the new tail now.
                let m = self.tracked(this).m;
                if !pair_overlaps(m.tail, self.root) {
                    self.tracked(this).id -= m.count;
                }
                let mut fresh = MDir::NULL;
                self.fetch(&mut fresh, m.tail)?;
                self.tracked(this).m = fresh;
            }
        }
        Ok(())
    }

    pub(super) fn tracked(&mut self, which: Owner) -> &mut Tracked {
        match which {
            Owner::Slot(index) => &mut self.slots[index].track,
            Owner::Temp | Owner::None => &mut self.temp,
        }
    }

    /// Commits, then deals with what that did to the rest: a pair emptied, or moved. littlefs's
    /// `lfs_dir_orphaningcommit`.
    fn orphaning_commit(&mut self, dir: &mut MDir, attrs: &[Attr<'_>], owner: Owner) -> Result<State, Error> {
        let mut lpair = dir.pair;
        let mut ldir = *dir;
        let mut pdir = MDir::NULL;
        let mut state = self.relocating_commit(&mut ldir, dir.pair, attrs, &mut pdir, owner)?;
        if pair_overlaps(dir.pair, lpair) {
            *dir = ldir;
        }
        if state == State::Dropped {
            // Its global state and its tail go to the pair before it.
            let mut gdelta = self.gdelta;
            self.bd.get_gstate(dir, &mut gdelta)?;
            self.gdelta = gdelta;
            lpair = pdir.pair;
            let tail = pair_bytes(dir.tail);
            let attr = [Attr::mem(mktag(TYPE_TAIL + u32::from(dir.split), 0x3ff, 8), &tail)];
            let mut unused = MDir::NULL;
            state = self.relocating_commit(&mut pdir, lpair, &attr, &mut unused, Owner::None)?;
            ldir = pdir;
        }
        let mut orphans = false;
        while state == State::Relocated {
            state = State::Done;
            if pair_overlaps(lpair, self.root) {
                self.root = ldir.pair;
            }
            for index in 0..=FILES {
                let this = if index == FILES {
                    Owner::Temp
                } else {
                    Owner::Slot(index)
                };
                let track = self.tracked(this);
                if track.used && pair_overlaps(lpair, track.m.pair) {
                    track.m.pair = ldir.pair;
                }
            }
            // Whoever pointed at the old pair has to point at the new one.
            let mut parent = MDir::NULL;
            let found = self.fs_parent(lpair, &mut parent);
            let mut tag = match found {
                Ok(tag) => Some(tag),
                Err(Error::NoEntry) => None,
                Err(error) => return Err(error),
            };
            let has_parent = tag.is_some();
            if let Some(found) = tag.as_mut() {
                self.prep_orphans(1);
                let mut moveid = 0x3ff;
                if self.gstate.has_move_here(parent.pair) {
                    moveid = tag_id(self.gstate.tag);
                    self.prep_move(0x3ff, [0, 0]);
                    if moveid < tag_id(*found) {
                        *found = found.wrapping_sub(mktag(0, 1, 0));
                    }
                }
                let ppair = parent.pair;
                let bytes = pair_bytes(ldir.pair);
                let attrs = [
                    if moveid != 0x3ff {
                        Attr::bare(mktag(TYPE_DELETE, moveid, 0))
                    } else {
                        Attr::noop()
                    },
                    Attr::mem(*found, &bytes),
                ];
                let mut unused = MDir::NULL;
                state = self.relocating_commit(&mut parent, ppair, &attrs, &mut unused, Owner::None)?;
                if state == State::Relocated {
                    lpair = ppair;
                    ldir = parent;
                    orphans = true;
                    continue;
                }
            }
            let mut pred = MDir::NULL;
            match self.fs_pred(lpair, &mut pred) {
                Ok(()) => {
                    if self.gstate.has_orphans() {
                        self.prep_orphans(-i32::from(has_parent));
                    }
                    let mut moveid = 0x3ff;
                    if self.gstate.has_move_here(pred.pair) {
                        moveid = tag_id(self.gstate.tag);
                        self.prep_move(0x3ff, [0, 0]);
                    }
                    lpair = pred.pair;
                    let bytes = pair_bytes(ldir.pair);
                    let attrs = [
                        if moveid != 0x3ff {
                            Attr::bare(mktag(TYPE_DELETE, moveid, 0))
                        } else {
                            Attr::noop()
                        },
                        Attr::mem(mktag(TYPE_TAIL + u32::from(pred.split), 0x3ff, 8), &bytes),
                    ];
                    let mut unused = MDir::NULL;
                    state = self.relocating_commit(&mut pred, lpair, &attrs, &mut unused, Owner::None)?;
                    ldir = pred;
                }
                Err(Error::NoEntry) => {
                    if has_parent {
                        return Err(Error::Corrupt);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(if orphans { State::Orphaned } else { State::Done })
    }

    /// Commits `attrs` to `dir`, and anything that has to follow. littlefs's `lfs_dir_commit`.
    pub(super) fn commit(&mut self, dir: &mut MDir, attrs: &[Attr<'_>], owner: Owner) -> Result<(), Error> {
        if self.orphaning_commit(dir, attrs, owner)? == State::Orphaned {
            self.deorphan(false)?;
        }
        Ok(())
    }

    /// The pair whose tail is `pair`.
    pub(super) fn fs_pred(&mut self, pair: [u32; 2], pdir: &mut MDir) -> Result<(), Error> {
        *pdir = MDir::start();
        let mut tortoise = Tortoise::new();
        while !pair_is_null(pdir.tail) {
            tortoise.check(pdir)?;
            if pair_overlaps(pdir.tail, pair) {
                return Ok(());
            }
            let tail = pdir.tail;
            self.fetch(pdir, tail)?;
        }
        Err(Error::NoEntry)
    }

    /// The pair with the directory entry pointing at `pair`, and that entry's tag.
    pub(super) fn fs_parent(&mut self, pair: [u32; 2], parent: &mut MDir) -> Result<u32, Error> {
        *parent = MDir::start();
        let mut tortoise = Tortoise::new();
        while !pair_is_null(parent.tail) {
            tortoise.check(parent)?;
            let tail = parent.tail;
            let found = self.bd.fetch_match(
                &self.gdisk,
                &mut self.seed,
                parent,
                tail,
                mktag(0x7ff, 0, 0x3ff),
                mktag(TYPE_DIRSTRUCT, 0, 8),
                None,
                &mut |bd, _, block, off| {
                    let mut bytes = [0; 8];
                    bd.read(block, off, &mut bytes)?;
                    Ok(if pair_overlaps(pair_from(&bytes), pair) {
                        Cmp::Eq
                    } else {
                        Cmp::Lt
                    })
                },
            );
            match found {
                Ok(0) | Err(Error::NoEntry) => {}
                Ok(tag) => return Ok(tag),
                Err(error) => return Err(error),
            }
        }
        Err(Error::NoEntry)
    }

    pub(super) fn prep_orphans(&mut self, orphans: i32) {
        self.gstate.tag = (self.gstate.tag as i32).wrapping_add(orphans) as u32;
        self.gstate.tag = (self.gstate.tag & !mktag(0x800, 0, 0)) | (u32::from(self.gstate.has_orphans()) << 31);
    }

    pub(super) fn prep_move(&mut self, id: u32, pair: [u32; 2]) {
        self.gstate.tag =
            (self.gstate.tag & !mktag(0x7ff, 0x3ff, 0)) | if id != 0x3ff { mktag(TYPE_DELETE, id, 0) } else { 0 };
        self.gstate.pair = if id != 0x3ff { pair } else { [0, 0] };
    }

    pub(super) fn prep_superblock(&mut self, needed: bool) {
        self.gstate.tag = (self.gstate.tag & !mktag(0, 0, 0x200)) | (u32::from(needed) << 9);
    }

    /// Rewrites the superblock in this version, if it was found in an older one.
    fn desuperblock(&mut self) -> Result<(), Error> {
        if !self.gstate.needs_superblock() {
            return Ok(());
        }
        let mut root = MDir::NULL;
        self.fetch(&mut root, self.root)?;
        let superblock = self.superblock_bytes();
        self.commit(
            &mut root,
            &[Attr::mem(mktag(TYPE_INLINESTRUCT, 0, 24), &superblock)],
            Owner::None,
        )?;
        self.prep_superblock(false);
        Ok(())
    }

    pub(super) fn superblock_bytes(&self) -> [u8; 24] {
        let mut out = [0; 24];
        for (index, value) in [
            DISK_VERSION_CURRENT,
            self.bd.block_size,
            self.bd.block_count,
            self.name_max,
            self.file_max,
            self.attr_max,
        ]
        .iter()
        .enumerate()
        {
            out[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    /// Finishes a move between directories that the power interrupted, by deleting where it came from.
    fn demove(&mut self) -> Result<(), Error> {
        if !self.gdisk.has_move() {
            return Ok(());
        }
        if type3(self.gdisk.tag) != TYPE_DELETE {
            return Err(Error::Corrupt);
        }
        let mut movedir = MDir::NULL;
        let pair = self.gdisk.pair;
        self.fetch(&mut movedir, pair)?;
        let moveid = tag_id(self.gdisk.tag);
        self.prep_move(0x3ff, [0, 0]);
        self.commit(&mut movedir, &[Attr::bare(mktag(TYPE_DELETE, moveid, 0))], Owner::None)
    }

    /// Finds pairs that nothing points to any more, or that their parent points past, and puts the list
    /// of pairs right. littlefs's `lfs_fs_deorphan`.
    pub(super) fn deorphan(&mut self, powerloss: bool) -> Result<(), Error> {
        if !self.gstate.has_orphans() {
            return Ok(());
        }
        let mut pass = 0;
        while pass < 2 {
            let mut pdir = MDir::start();
            let mut dir = MDir::NULL;
            let mut more = false;
            while !pair_is_null(pdir.tail) {
                let tail = pdir.tail;
                self.fetch(&mut dir, tail)?;
                if !pdir.split {
                    let mut parent = MDir::NULL;
                    let found = match self.fs_parent(pdir.tail, &mut parent) {
                        Ok(tag) => Some(tag),
                        Err(Error::NoEntry) => None,
                        Err(error) => return Err(error),
                    };
                    if pass == 0
                        && let Some(tag) = found
                    {
                        let mut bytes = [0; 8];
                        self.get(&parent, mktag(0x7ff, 0x3ff, 0), tag, &mut bytes)?;
                        let pair = pair_from(&bytes);
                        if !pair_in_sync(pair, pdir.tail) {
                            // A half-orphan: its parent knows where it moved to, and the list doesn't.
                            let mut moveid = 0x3ff;
                            if self.gstate.has_move_here(pdir.pair) {
                                moveid = tag_id(self.gstate.tag);
                                self.prep_move(0x3ff, [0, 0]);
                            }
                            let attrs = [
                                if moveid != 0x3ff {
                                    Attr::bare(mktag(TYPE_DELETE, moveid, 0))
                                } else {
                                    Attr::noop()
                                },
                                Attr::mem(mktag(TYPE_SOFTTAIL, 0x3ff, 8), &bytes),
                            ];
                            if self.orphaning_commit(&mut pdir, &attrs, Owner::None)? == State::Orphaned {
                                more = true;
                            }
                            continue;
                        }
                    }
                    if pass == 1 && found.is_none() && powerloss {
                        // A whole orphan: nothing points at it. The pair before it skips it.
                        let mut gdelta = self.gdelta;
                        self.bd.get_gstate(&dir, &mut gdelta)?;
                        self.gdelta = gdelta;
                        let tail = pair_bytes(dir.tail);
                        let attrs = [Attr::mem(mktag(TYPE_TAIL + u32::from(dir.split), 0x3ff, 8), &tail)];
                        if self.orphaning_commit(&mut pdir, &attrs, Owner::None)? == State::Orphaned {
                            more = true;
                        }
                        continue;
                    }
                }
                pdir = dir;
            }
            pass = if more { 0 } else { pass + 1 };
        }
        let orphans = self.gstate.orphans() as i32;
        self.prep_orphans(-orphans);
        Ok(())
    }

    /// What has to be done after mounting before the first change. littlefs's `lfs_fs_forceconsistency`.
    pub(super) fn force_consistency(&mut self) -> Result<(), Error> {
        self.desuperblock()?;
        self.demove()?;
        self.deorphan(true)
    }

    /// How many blocks are in use.
    pub fn fs_size(&mut self) -> Result<u32, Error> {
        let mut count = 0;
        self.traverse_blocks(false, &mut |_| count += 1)?;
        Ok(count)
    }
}

const DISK_VERSION_CURRENT: u32 = super::DISK_VERSION;
