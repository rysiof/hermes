//! littlefs against a model, against damage, against wear, and above all against losing power: every
//! program and erase of a workload is interrupted in turn, in each of four ways, and what mounts
//! afterwards has to be the tree as it was before the operation that was cut, or after it, and nothing
//! else. Then the power goes again in the middle of each write of what comes next. That it's littlefs's
//! own format is shown against the C library, by `tools/littlefs_peer`.

use super::*;
use crate::storage::power_flash::{CUTS, Cut, PowerFlash};
use crate::storage::sim::SimFlash;
use crate::testutil::Rng;
use std::collections::BTreeMap;
use std::format;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

/// A tree: each path, with a file's contents, or `None` for a directory.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

type Small = Lfs<SimFlash<Vec<u8>>, 64, 8, 4>;
type Cutting = Lfs<PowerFlash, 64, 8, 2>;

const BLOCK: usize = 512;

fn config(blocks: usize, cycles: i32) -> Config {
    sized(BLOCK, blocks, cycles)
}

fn sized(block: usize, blocks: usize, cycles: i32) -> Config {
    Config {
        block_size: block as u32,
        block_count: blocks as u32,
        prog_size: 4,
        block_cycles: cycles,
    }
}

fn small(blocks: usize) -> Small {
    let flash = SimFlash::new(vec![0; blocks * BLOCK], BLOCK, 4);
    Lfs::format(flash, &config(blocks, 20)).map_err(|(_, e)| e).unwrap()
}

fn remount<F: Flash, const C: usize, const L: usize, const N: usize>(
    lfs: Lfs<F, C, L, N>,
    config: &Config,
) -> Lfs<F, C, L, N> {
    Lfs::mount(lfs.into_flash(), config).map_err(|(_, e)| e).unwrap()
}

fn write_file<F: Flash, const C: usize, const L: usize, const N: usize>(
    lfs: &mut Lfs<F, C, L, N>,
    path: &str,
    data: &[u8],
) -> Result<(), Error> {
    let file = lfs.open(path, OpenFlags::CREATE)?;
    let written = lfs.write(&file, data);
    let closed = lfs.close(file);
    written?;
    closed
}

fn append_file<F: Flash, const C: usize, const L: usize, const N: usize>(
    lfs: &mut Lfs<F, C, L, N>,
    path: &str,
    data: &[u8],
) -> Result<(), Error> {
    let file = lfs.open(path, OpenFlags::APPEND)?;
    let written = lfs.write(&file, data);
    let closed = lfs.close(file);
    written?;
    closed
}

fn patch_file<F: Flash, const C: usize, const L: usize, const N: usize>(
    lfs: &mut Lfs<F, C, L, N>,
    path: &str,
    at: u32,
    data: &[u8],
) -> Result<(), Error> {
    let flags = OpenFlags {
        read: true,
        write: true,
        ..OpenFlags::default()
    };
    let file = lfs.open(path, flags)?;
    let written = lfs
        .seek(&file, SeekFrom::Start(at))
        .and_then(|_| lfs.write(&file, data));
    let closed = lfs.close(file);
    written?;
    closed
}

fn read_file<F: Flash, const C: usize, const L: usize, const N: usize>(
    lfs: &mut Lfs<F, C, L, N>,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let file = lfs.open(path, OpenFlags::READ)?;
    let mut out = vec![0; lfs.size(&file)? as usize];
    let mut done = 0;
    while done < out.len() {
        let got = lfs.read(&file, &mut out[done..])?;
        if got == 0 {
            return Err(Error::Corrupt);
        }
        done += got;
    }
    lfs.close(file)?;
    Ok(out)
}

fn tree<F: Flash, const C: usize, const L: usize, const N: usize>(lfs: &mut Lfs<F, C, L, N>) -> Result<Tree, Error> {
    let mut found = Tree::new();
    let mut pending = vec![String::from("/")];
    while let Some(dir) = pending.pop() {
        let mut entries = Vec::new();
        lfs.read_dir(&dir, &mut |info| {
            entries.push((info.name().to_string(), info.is_dir, info.size));
            true
        })?;
        for (name, is_dir, size) in entries {
            let path = if dir == "/" {
                format!("/{name}")
            } else {
                format!("{dir}/{name}")
            };
            if is_dir {
                pending.push(path.clone());
                found.insert(path, None);
            } else {
                let data = read_file(lfs, &path)?;
                assert_eq!(data.len(), size as usize, "{path}'s size");
                found.insert(path, Some(data));
            }
        }
    }
    Ok(found)
}

/// A tree's paths and sizes, for messages.
fn summary(tree: &Tree) -> Vec<(String, Option<usize>)> {
    tree.iter()
        .map(|(path, data)| (path.clone(), data.as_ref().map(Vec::len)))
        .collect()
}

fn pattern(seed: u32, length: usize) -> Vec<u8> {
    (0..length as u32)
        .map(|i| (i.wrapping_mul(31) ^ seed.wrapping_mul(97)) as u8)
        .collect()
}

#[test]
fn files_and_directories_survive_a_remount() {
    let mut lfs = small(64);
    write_file(&mut lfs, "hello.txt", b"hello, world").unwrap();
    let big = pattern(1, 5000);
    write_file(&mut lfs, "big.bin", &big).unwrap();
    lfs.mkdir("dir").unwrap();
    lfs.mkdir("dir/inner").unwrap();
    write_file(&mut lfs, "dir/inner/deep", b"deep").unwrap();
    let mut lfs = remount(lfs, &config(64, 20));
    assert_eq!(read_file(&mut lfs, "hello.txt").unwrap(), b"hello, world");
    assert_eq!(read_file(&mut lfs, "big.bin").unwrap(), big);
    assert_eq!(read_file(&mut lfs, "/dir/inner/deep").unwrap(), b"deep");
    assert!(lfs.stat("dir").unwrap().is_dir);
    assert_eq!(lfs.stat("big.bin").unwrap().size, 5000);
    assert_eq!(lfs.stat("dir/./inner/../inner/deep").unwrap().size, 4);
}

#[test]
fn asking_for_what_cant_be_done() {
    let mut lfs = small(32);
    lfs.mkdir("d").unwrap();
    write_file(&mut lfs, "d/f", b"x").unwrap();
    assert_eq!(lfs.mkdir("d"), Err(Error::Exists));
    assert_eq!(lfs.remove("d"), Err(Error::NotEmpty));
    assert_eq!(lfs.remove("nothing"), Err(Error::NoEntry));
    assert_eq!(lfs.open("d", OpenFlags::READ).err(), Some(Error::IsDir));
    assert_eq!(lfs.open("d/f/g", OpenFlags::CREATE).err(), Some(Error::NotDir));
    assert_eq!(lfs.open("missing", OpenFlags::READ).err(), Some(Error::NoEntry));
    assert_eq!(lfs.rename("d", "d/f"), Err(Error::NotDir));
    assert_eq!(lfs.open("..", OpenFlags::READ).err(), Some(Error::Invalid));
    let long = "x".repeat(256);
    assert_eq!(lfs.mkdir(&long), Err(Error::NameTooLong));
    let mut files = Vec::new();
    for i in 0..4 {
        files.push(lfs.open(&format!("open{i}"), OpenFlags::CREATE).unwrap());
    }
    assert_eq!(
        lfs.open("one_too_many", OpenFlags::CREATE).err(),
        Some(Error::TooManyOpen)
    );
    let stale = files[0];
    for file in files {
        lfs.close(file).unwrap();
    }
    assert_eq!(lfs.write(&stale, b"x"), Err(Error::BadHandle));
    let reading = lfs.open("d/f", OpenFlags::READ).unwrap();
    assert_eq!(lfs.write(&reading, b"x"), Err(Error::BadHandle));
    lfs.close(reading).unwrap();
}

#[test]
fn files_can_be_written_anywhere_in_them_and_cut_short() {
    let mut lfs = small(64);
    let mut model = pattern(3, 3000);
    write_file(&mut lfs, "f", &model).unwrap();
    patch_file(&mut lfs, "f", 1000, b"middle").unwrap();
    model[1000..1006].copy_from_slice(b"middle");
    patch_file(&mut lfs, "f", 3500, b"past").unwrap();
    model.resize(3500, 0);
    model.extend_from_slice(b"past");
    assert_eq!(read_file(&mut lfs, "f").unwrap(), model);
    let flags = OpenFlags {
        read: true,
        write: true,
        ..OpenFlags::default()
    };
    for size in [2000, 40, 0, 700] {
        let file = lfs.open("f", flags).unwrap();
        lfs.truncate(&file, size).unwrap();
        lfs.close(file).unwrap();
        model.resize(size as usize, 0);
        assert_eq!(read_file(&mut lfs, "f").unwrap(), model, "cut to {size}");
    }
    let file = lfs.open("f", OpenFlags::READ).unwrap();
    let mut piece = [0; 10];
    lfs.seek(&file, SeekFrom::End(-10)).unwrap();
    assert_eq!(lfs.read(&file, &mut piece).unwrap(), 10);
    assert_eq!(piece, [0; 10]);
    lfs.close(file).unwrap();
    let mut lfs = remount(lfs, &config(64, 20));
    assert_eq!(read_file(&mut lfs, "f").unwrap(), model);
}

#[test]
fn renames_within_and_between_directories() {
    let mut lfs = small(64);
    lfs.mkdir("a").unwrap();
    lfs.mkdir("b").unwrap();
    write_file(&mut lfs, "a/one", b"1").unwrap();
    write_file(&mut lfs, "a/two", &pattern(2, 2000)).unwrap();
    lfs.rename("a/one", "a/uno").unwrap();
    lfs.rename("a/two", "b/two").unwrap();
    write_file(&mut lfs, "b/old", b"replaced").unwrap();
    lfs.rename("a/uno", "b/old").unwrap();
    lfs.mkdir("a/sub").unwrap();
    lfs.rename("a/sub", "b/sub").unwrap();
    let mut lfs = remount(lfs, &config(64, 20));
    let found = tree(&mut lfs).unwrap();
    let mut expected = Tree::new();
    expected.insert("/a".into(), None);
    expected.insert("/b".into(), None);
    expected.insert("/b/sub".into(), None);
    expected.insert("/b/two".into(), Some(pattern(2, 2000)));
    expected.insert("/b/old".into(), Some(b"1".to_vec()));
    assert_eq!(found, expected);
}

#[test]
fn a_directory_splits_when_its_pair_fills_up() {
    let mut lfs = small(128);
    lfs.mkdir("many").unwrap();
    let mut expected = Tree::new();
    expected.insert("/many".into(), None);
    for i in 0..60 {
        let path = format!("/many/file{i:02}");
        let data = pattern(i, 40);
        write_file(&mut lfs, &path, &data).unwrap();
        expected.insert(path, Some(data));
    }
    let mut lfs = remount(lfs, &config(128, 20));
    assert_eq!(tree(&mut lfs).unwrap(), expected);
    for i in (0..60).step_by(2) {
        let path = format!("/many/file{i:02}");
        lfs.remove(&path).unwrap();
        expected.remove(&path);
    }
    let mut lfs = remount(lfs, &config(128, 20));
    assert_eq!(tree(&mut lfs).unwrap(), expected);
}

#[test]
fn space_comes_back_when_files_go() {
    let mut lfs = small(48);
    let empty = lfs.fs_size().unwrap();
    for round in 0..30 {
        write_file(&mut lfs, "big", &pattern(round, 8000)).unwrap();
        append_file(&mut lfs, "big", &pattern(round + 1, 1000)).unwrap();
        lfs.remove("big").unwrap();
    }
    assert!(
        lfs.fs_size().unwrap() <= empty + 2,
        "{} blocks in use, from {}",
        lfs.fs_size().unwrap(),
        empty
    );
    // The disk can be filled, and says so.
    let mut written = 0;
    loop {
        match write_file(&mut lfs, &format!("fill{written}"), &pattern(written, 2000)) {
            Ok(()) => written += 1,
            Err(Error::NoSpace) => break,
            Err(error) => panic!("{error:?}"),
        }
    }
    assert!(written >= 8, "only {written} files fitted");
    let mut lfs = remount(lfs, &config(48, 20));
    for i in 0..written {
        assert_eq!(read_file(&mut lfs, &format!("fill{i}")).unwrap(), pattern(i, 2000));
    }
}

/// Random operations, held up against a model, with a remount now and then.
#[test]
fn agrees_with_a_model() {
    for seed in 0..12 {
        let mut rng = Rng::new(seed);
        let blocks = 256;
        let cfg = config(blocks, 3 + seed as i32);
        let flash = SimFlash::new(vec![0; blocks * BLOCK], BLOCK, 4);
        let mut lfs: Small = Lfs::format(flash, &cfg).map_err(|(_, e)| e).unwrap();
        let mut model = Tree::new();
        for step in 0..300 {
            let dirs: Vec<String> = model
                .iter()
                .filter(|(_, v)| v.is_none())
                .map(|(k, _)| k.clone())
                .collect();
            let files: Vec<String> = model
                .iter()
                .filter(|(_, v)| v.is_some())
                .map(|(k, _)| k.clone())
                .collect();
            let parent = if dirs.is_empty() || rng.below(3) == 0 {
                String::new()
            } else {
                dirs[rng.pick(dirs.len())].clone()
            };
            let name = format!("{parent}/n{}", rng.below(12));
            match rng.below(10) {
                0..=2 if !model.contains_key(&name) || model[&name].is_some() => {
                    let data = pattern(step, [0, 10, 64, 65, 600, 2000][rng.pick(6)]);
                    write_file(&mut lfs, &name, &data).unwrap();
                    model.insert(name, Some(data));
                }
                3 if !files.is_empty() => {
                    let path = &files[rng.pick(files.len())];
                    let data = pattern(step, rng.pick(400));
                    append_file(&mut lfs, path, &data).unwrap();
                    model.get_mut(path).unwrap().as_mut().unwrap().extend_from_slice(&data);
                }
                4 if !files.is_empty() => {
                    let path = &files[rng.pick(files.len())];
                    let old = model[path].clone().unwrap();
                    let at = rng.pick(old.len() + 1);
                    let data = pattern(step, rng.pick(300));
                    patch_file(&mut lfs, path, at as u32, &data).unwrap();
                    let mut new = old;
                    if new.len() < at + data.len() {
                        new.resize(at + data.len(), 0);
                    }
                    new[at..at + data.len()].copy_from_slice(&data);
                    model.insert(path.clone(), Some(new));
                }
                5 if !model.contains_key(&name) && dirs.len() < 5 => {
                    lfs.mkdir(&name).unwrap();
                    model.insert(name, None);
                }
                6 if !files.is_empty() => {
                    let path = files[rng.pick(files.len())].clone();
                    lfs.remove(&path).unwrap();
                    model.remove(&path);
                }
                7 if !files.is_empty() && !model.contains_key(&name) => {
                    let path = files[rng.pick(files.len())].clone();
                    lfs.rename(&path, &name).unwrap();
                    let value = model.remove(&path).unwrap();
                    model.insert(name, value);
                }
                8 => {
                    let empty: Vec<String> = dirs
                        .iter()
                        .filter(|d| !model.keys().any(|k| k.starts_with(&format!("{d}/"))))
                        .cloned()
                        .collect();
                    if let Some(dir) = empty.first() {
                        lfs.remove(dir).unwrap();
                        model.remove(dir);
                    }
                }
                _ => {
                    lfs = remount(lfs, &cfg);
                }
            }
            assert_eq!(tree(&mut lfs).unwrap(), model, "seed {seed} step {step}");
        }
        let mut lfs = remount(lfs, &cfg);
        assert_eq!(tree(&mut lfs).unwrap(), model, "seed {seed}");
    }
}

#[test]
fn wear_spreads_across_every_block() {
    let blocks = 32;
    let cfg = config(blocks, 4);
    let mut lfs: Cutting = Lfs::format(PowerFlash::new(blocks, BLOCK, 4), &cfg)
        .map_err(|(_, e)| e)
        .unwrap();
    lfs.mkdir("d").unwrap();
    for round in 0..600 {
        write_file(&mut lfs, "d/counter", &pattern(round, 20)).unwrap();
        if round % 10 == 0 {
            write_file(&mut lfs, "data", &pattern(round, 1500)).unwrap();
        }
    }
    let counts = lfs.flash_mut().erase_counts.clone();
    let total: usize = counts.iter().sum();
    let most = *counts.iter().max().unwrap();
    let least = *counts.iter().min().unwrap();
    std::println!("erases per block: {counts:?}");
    assert!(least > 0, "a block was never used: {counts:?}");
    assert!(
        most * blocks <= 4 * total,
        "wear piles up: {most} of {total} on one block, {counts:?}"
    );
}

#[test]
fn a_program_cut_short_that_looks_erased_isnt_written_over() {
    // The power went as the next commit's first word was being programmed, and the bit that says
    // whether a tag is valid hadn't been yet, so it still reads as unwritten. Only the forward CRC
    // the last commit left tells that the rest of the word isn't erased any more. Appending there
    // would program it twice, which the flash here refuses.
    let blocks = 16;
    let cfg = config(blocks, -1);
    let mut lfs: Cutting = Lfs::format(PowerFlash::new(blocks, BLOCK, 4), &cfg)
        .map_err(|(_, e)| e)
        .unwrap();
    write_file(&mut lfs, "first", b"one").unwrap();
    let mut root = MDir::NULL;
    let pair = lfs.root;
    lfs.fetch(&mut root, pair).unwrap();
    assert!(root.erased);
    let at = root.pair[0] as usize * BLOCK + root.off as usize;
    let flash = lfs.flash_mut();
    assert!(flash.memory[at..at + 4].iter().all(|byte| *byte == 0xff));
    flash.memory[at + 2] = 0x5a;
    let mut lfs = remount(lfs, &cfg);
    let mut root = MDir::NULL;
    lfs.fetch(&mut root, pair).unwrap();
    assert!(!root.erased, "a word with bits programmed was taken for erased");
    write_file(&mut lfs, "second", b"two").unwrap();
    let mut lfs = remount(lfs, &cfg);
    assert_eq!(read_file(&mut lfs, "first").unwrap(), b"one");
    assert_eq!(read_file(&mut lfs, "second").unwrap(), b"two");
}

#[test]
fn damage_is_found_not_believed() {
    // A bit flipped anywhere in what's been written either can't be read, or reads as an older state
    // that once was, as the commit it's in fails its CRC. It never reads as something that never was.
    let blocks = 24;
    let cfg = config(blocks, -1);
    let mut lfs: Cutting = Lfs::format(PowerFlash::new(blocks, BLOCK, 4), &cfg)
        .map_err(|(_, e)| e)
        .unwrap();
    let mut states = vec![tree(&mut lfs).unwrap()];
    for i in 0..6u32 {
        // Each file is a commit to create it, and one with what's in it.
        let file = lfs.open(&format!("f{i}"), OpenFlags::CREATE).unwrap();
        states.push(tree(&mut lfs).unwrap());
        lfs.write(&file, &pattern(i, 30 + 10 * i as usize)).unwrap();
        lfs.close(file).unwrap();
        states.push(tree(&mut lfs).unwrap());
    }
    let image = lfs.into_flash();
    let mut rng = Rng::new(5);
    let mut believed = 0;
    for _ in 0..300 {
        let mut flash = image.clone();
        // In the metadata, which is where the superblock and root are.
        let at = rng.pick(2 * BLOCK);
        flash.memory[at] ^= 1 << rng.below(8);
        let Ok(mut lfs) = Cutting::mount(flash, &cfg) else {
            continue;
        };
        if let Ok(found) = tree(&mut lfs) {
            assert!(states.contains(&found), "a flip at {at} made {:?}", summary(&found));
            believed += usize::from(found != states[states.len() - 1]);
        }
    }
    // Most flips land in a commit that's then not believed, which takes the tree back to before it.
    assert!(believed > 30, "only {believed} flips went back to an older state");
}

/// What a workload does, one step at a time, as the trees there may be after each.
#[derive(Clone)]
enum Step {
    Write(String, Vec<u8>),
    Append(String, Vec<u8>),
    Patch(String, u32, Vec<u8>),
    Mkdir(String),
    Remove(String),
    Rename(String, String),
}

fn apply(lfs: &mut Cutting, step: &Step) -> Result<(), Error> {
    match step {
        Step::Write(path, data) => write_file(lfs, path, data),
        Step::Append(path, data) => append_file(lfs, path, data),
        Step::Patch(path, at, data) => patch_file(lfs, path, *at, data),
        Step::Mkdir(path) => lfs.mkdir(path),
        Step::Remove(path) => lfs.remove(path),
        Step::Rename(from, to) => lfs.rename(from, to),
    }
}

/// The trees there can be once a step has been cut short: before, after, and for a new file, there
/// with nothing in it, as creating it is one commit and its contents another.
fn outcomes(before: &Tree, step: &Step) -> Vec<Tree> {
    let mut after = before.clone();
    let mut middle = None;
    match step {
        Step::Write(path, data) => {
            if !before.contains_key(path) {
                let mut empty = before.clone();
                empty.insert(path.clone(), Some(Vec::new()));
                middle = Some(empty);
            }
            after.insert(path.clone(), Some(data.clone()));
        }
        Step::Append(path, data) => after.get_mut(path).unwrap().as_mut().unwrap().extend_from_slice(data),
        Step::Patch(path, at, data) => {
            let file = after.get_mut(path).unwrap().as_mut().unwrap();
            let at = *at as usize;
            if file.len() < at + data.len() {
                file.resize(at + data.len(), 0);
            }
            file[at..at + data.len()].copy_from_slice(data);
        }
        Step::Mkdir(path) => {
            after.insert(path.clone(), None);
        }
        Step::Remove(path) => {
            after.remove(path);
        }
        Step::Rename(from, to) => {
            let value = after.remove(from).unwrap();
            after.insert(to.clone(), value);
        }
    }
    let mut all = vec![before.clone(), after];
    all.extend(middle);
    all
}

/// Writes, appends, rewrites in the middle, directories made and removed, a directory big enough to
/// split, and renames within and between directories, which take the global move state.
fn workload() -> Vec<Step> {
    let mut steps = vec![
        Step::Mkdir("/a".into()),
        Step::Write("/a/small".into(), b"tiny".to_vec()),
        Step::Write("/big".into(), pattern(1, 1500)),
        Step::Mkdir("/b".into()),
        Step::Append("/big".into(), pattern(2, 700)),
        Step::Patch("/big".into(), 100, pattern(3, 40)),
        Step::Rename("/a/small".into(), "/b/moved".into()),
        Step::Write("/a/small".into(), pattern(4, 30)),
        Step::Rename("/big".into(), "/a/big".into()),
    ];
    for i in 0..9 {
        steps.push(Step::Write(format!("/b/f{i}"), pattern(10 + i, 50)));
    }
    steps.extend([
        Step::Rename("/b/f3".into(), "/b/f30".into()),
        Step::Remove("/b/f1".into()),
        Step::Mkdir("/a/c".into()),
        Step::Write("/a/c/x".into(), pattern(20, 200)),
        Step::Remove("/a/c/x".into()),
        Step::Remove("/a/c".into()),
        Step::Write("/a/big".into(), pattern(21, 600)),
        Step::Rename("/b/moved".into(), "/moved".into()),
    ]);
    steps
}

/// The workload, and then the same two small files rewritten over and over, which wears their pairs.
fn busy_workload() -> Vec<Step> {
    let mut steps = workload();
    for round in 0..10 {
        steps.push(Step::Write("/a/small".into(), pattern(40 + round, 20)));
        steps.push(Step::Write("/b/f2".into(), pattern(60 + round, 20)));
    }
    steps
}

#[derive(Default)]
struct Coverage {
    operations: usize,
    relocations: u32,
    crashes: usize,
    recovery_crashes: usize,
    remounts: usize,
}

/// What a change after a power cut has to leave: no move half done, no orphans flagged, and every pair
/// on the list of pairs either the superblock's chain or part of the tree, so that nothing's lost.
fn assert_tidy(lfs: &mut Cutting, context: &str) {
    assert!(lfs.gdisk.is_zero(), "{context}: global state left as {:?}", lfs.gdisk);
    let mut listed = Vec::new();
    let mut dir = MDir::start();
    while !disk::pair_is_null(dir.tail) {
        let tail = dir.tail;
        lfs.fetch(&mut dir, tail).unwrap();
        listed.push(dir.pair);
    }
    let mut in_tree = Vec::new();
    let mut pending = vec![lfs.root];
    while let Some(head) = pending.pop() {
        let mut pair = head;
        loop {
            let mut dir = MDir::NULL;
            lfs.fetch(&mut dir, pair).unwrap();
            in_tree.push(dir.pair);
            for id in 0..u32::from(dir.count) {
                let mut bytes = [0; 8];
                if let Ok(tag) = lfs.get(
                    &dir,
                    mktag(0x700, 0x3ff, 0),
                    mktag(disk::TYPE_STRUCT, id, 8),
                    &mut bytes,
                ) && disk::type3(tag) == disk::TYPE_DIRSTRUCT
                {
                    pending.push(disk::pair_from(&bytes));
                }
            }
            if !dir.split {
                break;
            }
            pair = dir.tail;
        }
    }
    let root = listed
        .iter()
        .position(|pair| disk::pair_overlaps(*pair, lfs.root))
        .unwrap_or_else(|| panic!("{context}: the root isn't on the list"));
    for pair in &listed[root..] {
        assert!(
            in_tree.iter().any(|known| disk::pair_overlaps(*known, *pair)),
            "{context}: {pair:?} is on the list of pairs, and nothing points at it"
        );
    }
    for pair in &in_tree {
        assert!(
            listed.iter().any(|known| disk::pair_overlaps(*known, *pair)),
            "{context}: {pair:?} is in the tree and not on the list"
        );
    }
}

fn mount_after(flash: PowerFlash, cfg: &Config, context: &str) -> Cutting {
    let mut flash = flash;
    flash.restore();
    match Cutting::mount(flash, cfg) {
        Ok(lfs) => lfs,
        Err((_, error)) => panic!("{context}: doesn't mount after losing power: {error:?}"),
    }
}

/// Cuts the power at every write and erase of the workload, in every way, and checks what mounts.
fn every_cut(block: usize, blocks: usize, cycles: i32, recovery_every: usize, steps: Vec<Step>) -> Coverage {
    let cfg = sized(block, blocks, cycles);
    let base: Cutting = Lfs::format(PowerFlash::new(blocks, block, 4), &cfg)
        .map_err(|(_, e)| e)
        .unwrap();
    let base = base.into_flash();
    // How many operations each step takes, done without a cut.
    let mut clean = mount_after(base.clone(), &cfg, "clean");
    clean.flash_mut().operations = 0;
    let mut ends = Vec::new();
    let mut trees = vec![Tree::new()];
    for step in &steps {
        apply(&mut clean, step).unwrap();
        ends.push(clean.flash_mut().operations);
        trees.push(tree(&mut clean).unwrap());
    }
    let total = *ends.last().unwrap();
    let mut coverage = Coverage {
        operations: total,
        relocations: clean.relocations(),
        ..Coverage::default()
    };
    for budget in 0..total {
        let index = ends.iter().position(|end| budget < *end).unwrap();
        for (kind, cut) in CUTS.iter().enumerate() {
            let context = format!(
                "{blocks} blocks of {block}, cycles {cycles}: cut {cut:?} at operation {budget}, in step {index}"
            );
            let mut flash = base.clone();
            flash.operations = 0;
            flash.arm(budget, *cut, (budget * 4 + kind) as u64 + 1);
            let mut lfs = mount_after(flash, &cfg, &context);
            // `mount_after` restored the power, so it's armed again for the workload itself.
            lfs.flash_mut().arm(budget, *cut, (budget * 4 + kind) as u64 + 1);
            let mut failed = None;
            for (number, step) in steps.iter().enumerate() {
                if apply(&mut lfs, step).is_err() {
                    failed = Some(number);
                    break;
                }
            }
            assert_eq!(failed, Some(index), "{context}: the power went in another step");
            coverage.crashes += 1;
            let flash = lfs.into_flash();
            let allowed = outcomes(&trees[index], &steps[index]);
            let mut lfs = mount_after(flash.clone(), &cfg, &context);
            let found = tree(&mut lfs).unwrap_or_else(|error| panic!("{context}: reading back: {error:?}"));
            assert!(
                allowed.contains(&found),
                "{context}: found {:?}, which isn't any of {:?}",
                summary(&found),
                allowed.iter().map(summary).collect::<Vec<_>>()
            );
            coverage.remounts += 1;
            // It goes on, finishing whatever the cut left undone first.
            let mut flash = lfs.into_flash();
            flash.operations = 0;
            let mut lfs = mount_after(flash.clone(), &cfg, &context);
            let more = pattern(99, 90);
            write_file(&mut lfs, "/after", &more).unwrap_or_else(|error| panic!("{context}: writing after: {error:?}"));
            let recovery = lfs.flash_mut().operations;
            let mut lfs = mount_after(lfs.into_flash(), &cfg, &context);
            let mut expected = found.clone();
            expected.insert("/after".into(), Some(more.clone()));
            assert_eq!(tree(&mut lfs).unwrap(), expected, "{context}: after going on");
            assert_tidy(&mut lfs, &context);
            coverage.remounts += 1;
            // And again, losing power at every operation of going on, which is when a move left half
            // done or an orphan gets put right.
            if budget % recovery_every == 0 && *cut == Cut::Torn {
                for second in 0..recovery {
                    let mut again = flash.clone();
                    again.arm(second, Cut::Torn, second as u64 + 7);
                    let mut lfs = Cutting::mount(again, &cfg).map_err(|(_, e)| e).unwrap();
                    lfs.flash_mut().arm(second, Cut::Torn, second as u64 + 7);
                    assert!(
                        write_file(&mut lfs, "/after", &more).is_err(),
                        "{context}: the second cut, {second}"
                    );
                    coverage.recovery_crashes += 1;
                    let mut lfs = mount_after(lfs.into_flash(), &cfg, &context);
                    let found_again = tree(&mut lfs).unwrap();
                    let mut empty = found.clone();
                    empty.insert("/after".into(), Some(Vec::new()));
                    assert!(
                        found_again == found || found_again == expected || found_again == empty,
                        "{context}: second cut at {second}: found {found_again:?}"
                    );
                    coverage.remounts += 1;
                }
            }
        }
    }
    std::println!(
        "power loss coverage: {blocks} blocks of {block} bytes, block_cycles {cycles}: {} operations cut in turn, each 4 ways, with {} pairs moved; {} crashes in the workload, {} more in recovery; {} remounts checked",
        coverage.operations,
        coverage.relocations,
        coverage.crashes,
        coverage.recovery_crashes,
        coverage.remounts,
    );
    coverage
}

#[test]
fn losing_power_at_every_operation() {
    let coverage = every_cut(BLOCK, 48, -1, 3, workload());
    assert!(coverage.operations > 100, "only {} operations", coverage.operations);
    assert_eq!(coverage.crashes, coverage.operations * CUTS.len());
    assert!(coverage.recovery_crashes > coverage.operations / 3);
}

#[test]
fn losing_power_at_every_operation_while_pairs_move() {
    // Pairs worn out after a few erases move to new blocks, which takes parents and the list of pairs
    // being put right, and grows the superblock's chain.
    let coverage = every_cut(256, 64, 2, 3, busy_workload());
    assert!(coverage.operations > 100, "only {} operations", coverage.operations);
    assert!(coverage.relocations >= 3, "only {} pairs moved", coverage.relocations);
}

/// Losing power while the first format is going on leaves nothing mountable, or an empty filesystem.
#[test]
fn losing_power_during_the_format() {
    let cfg = config(16, -1);
    let mut cut = 0;
    loop {
        let mut flash = PowerFlash::new(16, BLOCK, 4);
        flash.arm(cut, Cut::Torn, cut as u64 + 3);
        match Cutting::format(flash, &cfg) {
            Ok(_) => break,
            Err((mut flash, _)) => {
                flash.restore();
                if let Ok(mut lfs) = Cutting::mount(flash, &cfg) {
                    assert_eq!(tree(&mut lfs).unwrap(), Tree::new());
                }
            }
        }
        cut += 1;
    }
    assert!(cut >= 3, "only {cut} operations to format");
}
