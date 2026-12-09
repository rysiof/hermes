use super::*;
use crate::ethernet::models::{Bytes, SharedBytes};
use std::cell::RefCell;
use std::rc::Rc;
use std::string::String;
use std::vec;
use std::vec::Vec;

const BASE: u64 = 0x4000_0000;
const RAMFB_KEY: u16 = 0x23;

/// The device, as QEMU's `fw_cfg.c` has it: items by key, a position in the selected one, files in a directory,
/// and DMA that reads its descriptor from memory and does the transfer before returning.
struct Model {
    items: Vec<(u16, Vec<u8>, bool)>,
    selected: Option<usize>,
    offset: usize,
    memory: Bytes,
    features: u32,
    signature: [u8; 4],
    /// What each DMA write did: the key and the bytes.
    writes: Vec<(u16, Vec<u8>)>,
    /// Descriptors seen, by their address.
    kicks: Vec<u64>,
}

impl Model {
    fn new(files: &[(&str, u16, usize)]) -> Rc<RefCell<Self>> {
        let mut directory = (files.len() as u32).to_be_bytes().to_vec();
        let mut items = vec![];
        for &(name, key, size) in files {
            directory.extend_from_slice(&(size as u32).to_be_bytes());
            directory.extend_from_slice(&key.to_be_bytes());
            directory.extend_from_slice(&[0, 0]);
            let mut padded = [0u8; FILE_NAME];
            padded[..name.len()].copy_from_slice(name.as_bytes());
            directory.extend_from_slice(&padded);
            items.push((key, vec![0; size], true));
        }
        items.push((KEY_FILE_DIR, directory, false));
        items.push((KEY_UUID, (1..=16).collect(), false));
        Rc::new(RefCell::new(Self {
            items,
            selected: None,
            offset: 0,
            memory: Bytes::new(BASE, 256),
            features: FEATURE_TRADITIONAL | FEATURE_DMA,
            signature: SIGNATURE,
            writes: vec![],
            kicks: vec![],
        }))
    }

    fn item(&self, key: u16) -> &[u8] {
        &self.items.iter().find(|item| item.0 == key).unwrap().1
    }

    fn select(&mut self, key: u16) {
        if key == KEY_SIGNATURE {
            let signature = self.signature.to_vec();
            self.items.retain(|item| item.0 != KEY_SIGNATURE);
            self.items.push((KEY_SIGNATURE, signature, false));
        }
        if key == KEY_ID {
            let features = self.features.to_le_bytes().to_vec();
            self.items.retain(|item| item.0 != KEY_ID);
            self.items.push((KEY_ID, features, false));
        }
        self.selected = self.items.iter().position(|item| item.0 == key);
        self.offset = 0;
    }

    fn be32(&self, address: u64) -> u32 {
        u32::from_be_bytes(self.memory.slice(address, 4).try_into().unwrap())
    }

    /// As `fw_cfg_dma_transfer`: a write has to fit what's left of the item, which has to be writable.
    fn transfer(&mut self, descriptor: u64) {
        self.kicks.push(descriptor);
        let control = self.be32(descriptor);
        let length = self.be32(descriptor + 4) as usize;
        let address = u64::from_be_bytes(self.memory.slice(descriptor + 8, 8).try_into().unwrap());
        if control & DMA_SELECT != 0 {
            self.select((control >> 16) as u16);
        }
        let mut result = 0u32;
        if control & DMA_WRITE != 0 && length > 0 {
            match self.selected {
                Some(index) if self.items[index].2 && self.offset + length <= self.items[index].1.len() => {
                    let data = self.memory.slice(address, length).to_vec();
                    let at = self.offset;
                    self.items[index].1[at..at + length].copy_from_slice(&data);
                    self.offset += length;
                    let key = self.items[index].0;
                    self.writes.push((key, data));
                }
                _ => result = DMA_ERROR,
            }
        }
        self.memory
            .slice_mut(descriptor, 4)
            .copy_from_slice(&result.to_be_bytes());
    }
}

struct ModelPort(Rc<RefCell<Model>>);

impl Port for ModelPort {
    fn select(&mut self, key: u16) {
        self.0.borrow_mut().select(key);
    }

    fn read(&mut self) -> u8 {
        let mut model = self.0.borrow_mut();
        let Some(index) = model.selected else { return 0 };
        let byte = model.items[index].1.get(model.offset).copied().unwrap_or(0);
        model.offset += 1;
        byte
    }

    fn dma(&mut self, descriptor: u64) {
        self.0.borrow_mut().transfer(descriptor);
    }
}

fn memory(model: &Rc<RefCell<Model>>) -> SharedBytes<Model> {
    SharedBytes(model.clone(), |m| &m.memory, |m| &mut m.memory)
}

fn qemu() -> Rc<RefCell<Model>> {
    Model::new(&[
        ("bootorder", 0x20, 8),
        ("etc/ramfb-other", 0x21, 28),
        ("etc/ramfb", RAMFB_KEY, RAMFB_SETTINGS),
        ("etc/table-loader", 0x24, 4096),
    ])
}

#[test]
fn its_features_are_read_once_its_signature_is_qemus() {
    let model = qemu();
    assert_eq!(
        features(&mut ModelPort(model.clone())),
        Ok(FEATURE_TRADITIONAL | FEATURE_DMA)
    );
    model.borrow_mut().signature = *b"QEMV";
    assert_eq!(features(&mut ModelPort(model)), Err(FwCfgError::Absent));
}

#[test]
fn a_file_is_found_by_its_whole_name_and_only_that() {
    let model = qemu();
    let mut port = ModelPort(model);
    assert_eq!(
        find_file(&mut port, "etc/ramfb"),
        Ok(File {
            key: RAMFB_KEY,
            size: 28
        })
    );
    assert_eq!(find_file(&mut port, "bootorder"), Ok(File { key: 0x20, size: 8 }));
    assert_eq!(find_file(&mut port, "etc/ramf"), Err(FwCfgError::NotFound));
    assert_eq!(find_file(&mut port, "etc/table-loader2"), Err(FwCfgError::NotFound));
    // A name as long as the entry, with no NUL after it.
    let long: String = core::iter::repeat_n('x', FILE_NAME).collect();
    let model = Model::new(&[(long.as_str(), 0x30, 4)]);
    assert_eq!(find_file(&mut ModelPort(model), &long), Ok(File { key: 0x30, size: 4 }));
}

#[test]
fn a_directory_that_counts_more_files_than_there_can_be_is_not_read_through() {
    let model = qemu();
    model
        .borrow_mut()
        .items
        .iter_mut()
        .find(|item| item.0 == KEY_FILE_DIR)
        .unwrap()
        .1[..4]
        .copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(find_file(&mut ModelPort(model), "etc/ramfb"), Err(FwCfgError::Absent));
}

#[test]
fn a_write_is_one_descriptor_big_endian_that_selects_and_writes_the_item_from_its_start() {
    let model = qemu();
    let data: Vec<u8> = (0..28).collect();
    write(&mut ModelPort(model.clone()), &mut memory(&model), RAMFB_KEY, &data).unwrap();
    let model = model.borrow();
    assert_eq!(model.kicks, [BASE]);
    assert_eq!(model.writes, [(RAMFB_KEY, data.clone())]);
    assert_eq!(model.item(RAMFB_KEY), &data[..]);
    // The descriptor and the data were in memory before the device was told, which a barrier says.
    assert!(model.memory.barriers.get() >= 1);
}

#[test]
fn a_write_the_device_refuses_or_one_too_big_for_the_memory_fails() {
    let model = qemu();
    // Longer than the file.
    let data = [0u8; 29];
    assert_eq!(
        write(&mut ModelPort(model.clone()), &mut memory(&model), RAMFB_KEY, &data),
        Err(FwCfgError::Device)
    );
    // An item that isn't writable.
    assert_eq!(
        write(&mut ModelPort(model.clone()), &mut memory(&model), KEY_UUID, &[1]),
        Err(FwCfgError::Device)
    );
    // More than the memory has room for after the descriptor.
    let big = [0u8; 256 - DESCRIPTOR + 1];
    assert_eq!(
        write(&mut ModelPort(model.clone()), &mut memory(&model), 0x24, &big),
        Err(FwCfgError::TooBig)
    );
    assert!(model.borrow().writes.is_empty());
}

#[test]
fn ramfb_is_told_where_its_framebuffer_is_in_xrgb8888_big_endian() {
    let model = qemu();
    start_ramfb(
        &mut ModelPort(model.clone()),
        &mut memory(&model),
        0x1234_5000,
        320,
        240,
    )
    .unwrap();
    let model = model.borrow();
    let settings = model.item(RAMFB_KEY);
    assert_eq!(&settings[0..8], &0x1234_5000u64.to_be_bytes());
    assert_eq!(&settings[8..12], b"42RX");
    assert_eq!(&settings[12..16], &[0; 4]);
    assert_eq!(&settings[16..20], &320u32.to_be_bytes());
    assert_eq!(&settings[20..24], &240u32.to_be_bytes());
    assert_eq!(&settings[24..28], &1280u32.to_be_bytes());
}

#[test]
fn ramfb_needs_dma_its_file_and_the_files_length() {
    let model = qemu();
    model.borrow_mut().features = FEATURE_TRADITIONAL;
    assert_eq!(
        start_ramfb(&mut ModelPort(model.clone()), &mut memory(&model), 0x1000, 320, 240),
        Err(FwCfgError::NoDma)
    );
    let model = Model::new(&[("bootorder", 0x20, 8)]);
    assert_eq!(
        start_ramfb(&mut ModelPort(model.clone()), &mut memory(&model), 0x1000, 320, 240),
        Err(FwCfgError::NotFound)
    );
    let model = Model::new(&[("etc/ramfb", RAMFB_KEY, 24)]);
    assert_eq!(
        start_ramfb(&mut ModelPort(model.clone()), &mut memory(&model), 0x1000, 320, 240),
        Err(FwCfgError::TooBig)
    );
    assert!(model.borrow().writes.is_empty());
}
