//! PSA's secure services behind `Call::Psa`, in FF-M's SFN model: each call runs the service's
//! function on the caller's thread, on this image's one call stack, and returns. What's here is
//! what `hermes_psa` can't do itself: check each buffer the caller names, copy it in before it's
//! used and out after, find the memory the stores are in, measure the images, and get entropy.

use crate::{SECURE_ALIAS, nonsecure_buffer};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes_crypto::hash::sha256;
use hermes_psa::abi::{Control, IoVec, MAX_BUFFER, MAX_IOVEC, Service, Status};
use hermes_psa::{Partitions, Services, attest, its, ps};
use zeroize::Zeroize;

const PARTITIONS: Partitions = Partitions {
    crypto: cfg!(CONFIG_TFM_PARTITION_CRYPTO),
    its: cfg!(CONFIG_TFM_PARTITION_INTERNAL_TRUSTED_STORAGE),
    ps: cfg!(CONFIG_TFM_PARTITION_PROTECTED_STORAGE),
    attestation: cfg!(CONFIG_TFM_PARTITION_INITIAL_ATTESTATION),
};

/// The development initial attestation key: SHA-256 of "hermes qemu_cortex_m33_ns development
/// initial attestation key", as a P-256 scalar. Built in, the same in every image, as TF-M's
/// development builds for its boards have one: a product's would be provisioned into the device,
/// and never be in its source. The host's verifier holds only its public key.
const IAK: [u8; 32] = [
    0x14, 0xfc, 0x7f, 0x0c, 0x14, 0xb7, 0x62, 0x51, 0xd0, 0xc6, 0xff, 0x32, 0xe2, 0x05, 0xea, 0x6d, 0xa7, 0xbc, 0x81,
    0x14, 0x5b, 0x9b, 0x96, 0xfd, 0x0f, 0xe3, 0x6a, 0xde, 0xa4, 0x85, 0x6c, 0xc4,
];

/// SHA-256 of each image, as it was at boot.
pub struct Measured {
    secure: [u8; 32],
    nonsecure: [u8; 32],
}

/// This image's code from `start` to `end`, and the Non-secure image's code memory, all of it.
pub fn measure(start: usize, end: usize, nonsecure: usize, len: usize) -> Measured {
    // SAFETY: this image's own code memory, and the Non-secure image's at its Secure alias, which
    // the MPC still gives Secure state: both read only.
    unsafe {
        Measured {
            secure: sha256(core::slice::from_raw_parts(start as *const u8, end - start)),
            nonsecure: sha256(core::slice::from_raw_parts(nonsecure as *const u8, len)),
        }
    }
}

/// Where the two stores are.
pub struct Storage {
    its: usize,
    /// Protected Storage's medium, which the MPC gives to Non-secure state.
    pub ps: (usize, usize),
}

impl Storage {
    /// From the devicetree, which has to agree with the linker script about ITS.
    pub fn from_devicetree(its: (usize, usize)) -> Result<Self, &'static str> {
        use hermes_dt::labels::{tfm_its_partition, tfm_ps_partition};
        if its
            != (
                tfm_its_partition::REG_ADDR,
                tfm_its_partition::REG_ADDR + tfm_its_partition::REG_SIZE,
            )
        {
            return Err("secure.ld and the devicetree disagree about tfm_its_partition");
        }
        if size_of::<its::Image>() > tfm_its_partition::REG_SIZE || !its.0.is_multiple_of(align_of::<its::Image>()) {
            return Err("Internal Trusted Storage doesn't fit tfm_its_partition");
        }
        let ps = (tfm_ps_partition::REG_ADDR, tfm_ps_partition::REG_SIZE);
        if ps.0 & SECURE_ALIAS != 0 || crate::given_away(ps.0, 1) {
            return Err("tfm_ps_partition is Secure, or Non-secure state's own memory");
        }
        Ok(Self { its: its.0, ps })
    }
}

/// Protected Storage's medium: Non-secure memory, which may change at any time, so it's only ever
/// read and written a byte at a time, by volatile accesses.
pub struct Medium {
    base: usize,
    len: usize,
}

impl ps::Medium for Medium {
    fn size(&self) -> usize {
        self.len
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        assert!(offset + out.len() <= self.len);
        copy_in(self.base + offset, out);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        assert!(offset + data.len() <= self.len);
        copy_out(self.base + offset, data);
    }
}

fn copy_in(address: usize, out: &mut [u8]) {
    for (i, byte) in out.iter_mut().enumerate() {
        // SAFETY: Non-secure memory the caller checked, read as Non-secure state would.
        *byte = unsafe { ((address + i) as *const u8).read_volatile() };
    }
}

fn copy_out(address: usize, data: &[u8]) {
    for (i, byte) in data.iter().enumerate() {
        // SAFETY: as in `copy_in`, written.
        unsafe { ((address + i) as *mut u8).write_volatile(*byte) };
    }
}

/// 48 bytes from the host's `/dev/urandom`, by semihosting: the AN505 has no TRNG, and this stands
/// in for one. It's a model's, not a device's: the Non-secure image could ask the host too.
fn host_entropy() -> Result<[u8; 48], &'static str> {
    fn semihost(op: u32, args: &[u32]) -> i32 {
        let result: i32;
        // SAFETY: a semihosting call, which QEMU answers; it reads the block, and for SYS_READ
        // writes the buffer the block names, which is why this isn't `nomem`.
        unsafe { asm!("bkpt #0xab", inout("r0") op as i32 => result, in("r1") args.as_ptr(), options(nostack)) };
        result
    }
    const SYS_OPEN: u32 = 0x01;
    const SYS_CLOSE: u32 = 0x02;
    const SYS_READ: u32 = 0x06;
    const READ_BINARY: u32 = 1;
    let name = b"/dev/urandom\0";
    let handle = semihost(SYS_OPEN, &[name.as_ptr() as u32, READ_BINARY, name.len() as u32 - 1]);
    if handle < 0 {
        return Err("no entropy: the host's /dev/urandom won't open by semihosting");
    }
    let mut out = [0; 48];
    let left = semihost(SYS_READ, &[handle as u32, out.as_mut_ptr() as u32, out.len() as u32]);
    semihost(SYS_CLOSE, &[handle as u32]);
    if left != 0 || out == [0; 48] {
        return Err("no entropy: the host's /dev/urandom read short");
    }
    Ok(out)
}

/// What only the call inside, by `BUSY`, or the boot before any call, may reach.
struct Exclusive<T>(UnsafeCell<T>);

// SAFETY: reached only by the one call that set BUSY, or by the boot before Non-secure state runs.
unsafe impl<T> Sync for Exclusive<T> {}

static SERVICES: Exclusive<Option<Services<'static, Medium>>> = Exclusive(UnsafeCell::new(None));
/// Whether a call is inside. The Non-secure side lets one thread in at a time, but nothing here
/// takes its word for that: a second call while one is inside is refused.
static BUSY: AtomicBool = AtomicBool::new(false);
/// Each buffer copied in, then each to copy out.
static SCRATCH: Exclusive<[[u8; MAX_BUFFER]; 2 * MAX_IOVEC]> =
    Exclusive(UnsafeCell::new([[0; MAX_BUFFER]; 2 * MAX_IOVEC]));

/// What came up, for the boot log.
pub struct Started {
    its: Option<its::Opened>,
}

impl fmt::Display for Started {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "PSA services in the SFN model:")?;
        for (here, name) in [
            (PARTITIONS.crypto, " crypto"),
            (PARTITIONS.its, " its"),
            (PARTITIONS.ps, " ps"),
            (PARTITIONS.attestation, " attestation"),
        ] {
            if here {
                f.write_str(name)?;
            }
        }
        match self.its {
            Some(its::Opened::Kept(boots)) => write!(f, "; ITS kept, boot {boots}"),
            Some(its::Opened::Formatted) => write!(f, "; ITS new, with a new HUK"),
            None => Ok(()),
        }
    }
}

/// Starts the services, before the Non-secure image runs.
pub fn start(storage: Storage, measured: Measured) -> Result<Started, &'static str> {
    let entropy = host_entropy()?;
    // SAFETY: the linker script keeps this memory out of every section, for this alone, and it's
    // aligned and big enough, as `Storage` checked; any bytes are an `its::Image`.
    let image = PARTITIONS
        .its
        .then(|| unsafe { &mut *(storage.its as *mut its::Image) });
    let medium = Medium {
        base: storage.ps.0,
        len: storage.ps.1,
    };
    let mut services = Services::new(&entropy, PARTITIONS, image, Some(medium));
    let mut boot_seed = [0; 32];
    services
        .random(&mut boot_seed)
        .map_err(|_| "no entropy for the boot seed")?;
    if PARTITIONS.attestation {
        let components = [
            attest::Component {
                kind: "SPE",
                measurement: measured.secure,
            },
            attest::Component {
                kind: "NSPE",
                measurement: measured.nonsecure,
            },
        ];
        let identity =
            attest::Identity::new(&IAK, measured.secure, boot_seed, components).ok_or("the IAK isn't a P-256 key")?;
        services.set_attestation(identity);
    }
    let started = Started {
        its: services.its_opened(),
    };
    // SAFETY: nothing calls in until the Non-secure image runs, which is after this.
    unsafe { *SERVICES.0.get() = Some(services) };
    Ok(started)
}

/// One call from Non-secure state, one at a time.
pub fn call(control: u32, in_vec: usize, out_vec: usize) -> Status {
    if BUSY.swap(true, SeqCst) {
        return Status::CONNECTION_BUSY;
    }
    // SAFETY: BUSY lets one call in at a time, and nothing else touches either.
    let (services, scratch) = unsafe { (&mut *SERVICES.0.get(), &mut *SCRATCH.0.get()) };
    let status = match services {
        Some(services) => call_with(services, scratch, Control::from_word(control), in_vec, out_vec),
        None => Status::BAD_STATE,
    };
    for buffer in scratch.iter_mut() {
        buffer.zeroize();
    }
    BUSY.store(false, SeqCst);
    status
}

/// The caller's array of `IoVec` at `address`, of `count`, once, into Secure memory, so that what's
/// checked is what's used.
fn vectors(address: usize, count: usize, write: bool) -> Result<[IoVec; MAX_IOVEC], Status> {
    let mut vectors = [IoVec::default(); MAX_IOVEC];
    if count == 0 {
        return Ok(vectors);
    }
    if !address.is_multiple_of(4) || !nonsecure_buffer(address, count * size_of::<IoVec>(), write) {
        return Err(Status::PROGRAMMER_ERROR);
    }
    for (i, vector) in vectors.iter_mut().take(count).enumerate() {
        let mut words = [0; 8];
        copy_in(address + i * size_of::<IoVec>(), &mut words);
        vector.base = u32::from_le_bytes(words[0..4].try_into().unwrap());
        vector.len = u32::from_le_bytes(words[4..8].try_into().unwrap());
    }
    Ok(vectors)
}

// With no partitions at all, nothing is dispatched to, and what's checked goes unused.
#[cfg_attr(
    not(any(
        CONFIG_TFM_PARTITION_CRYPTO,
        CONFIG_TFM_PARTITION_INTERNAL_TRUSTED_STORAGE,
        CONFIG_TFM_PARTITION_INITIAL_ATTESTATION
    )),
    allow(unused_variables)
)]
fn call_with(
    services: &mut Services<'static, Medium>,
    scratch: &mut [[u8; MAX_BUFFER]; 2 * MAX_IOVEC],
    control: Control,
    in_vec: usize,
    out_vec: usize,
) -> Status {
    if control.ins > MAX_IOVEC || control.outs > MAX_IOVEC {
        return Status::PROGRAMMER_ERROR;
    }
    let (ins, outs) = match (
        vectors(in_vec, control.ins, false),
        vectors(out_vec, control.outs, true),
    ) {
        (Ok(ins), Ok(outs)) => (ins, outs),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let (in_buffers, out_buffers) = scratch.split_at_mut(MAX_IOVEC);
    for (vector, buffer) in ins.iter().zip(in_buffers.iter_mut()).take(control.ins) {
        let (base, len) = (vector.base as usize, vector.len as usize);
        if len > MAX_BUFFER {
            return Status::INVALID_ARGUMENT;
        }
        if !nonsecure_buffer(base, len, false) {
            return Status::PROGRAMMER_ERROR;
        }
        copy_in(base, &mut buffer[..len]);
    }
    let mut out_lens = [0; MAX_IOVEC];
    for (i, vector) in outs.iter().enumerate().take(control.outs) {
        // Only as much as the service could fill is checked and used.
        let (base, len) = (vector.base as usize, (vector.len as usize).min(MAX_BUFFER));
        if !nonsecure_buffer(base, len, true) {
            return Status::PROGRAMMER_ERROR;
        }
        out_lens[i] = len;
    }

    let in_slices: [&[u8]; MAX_IOVEC] = core::array::from_fn(|i| &in_buffers[i][..ins[i].len as usize]);
    let mut out_iter = out_buffers.iter_mut();
    let mut out_slices: [&mut [u8]; MAX_IOVEC] = core::array::from_fn(|i| &mut out_iter.next().unwrap()[..out_lens[i]]);
    let (ins_used, outs_used) = (&in_slices[..control.ins], &mut out_slices[..control.outs]);
    let function = control.function;
    let result: Result<hermes_psa::Written, Status> = match Service::from_u8(control.service) {
        #[cfg(CONFIG_TFM_PARTITION_CRYPTO)]
        Some(Service::Crypto) => services.crypto(function, ins_used, outs_used),
        #[cfg(CONFIG_TFM_PARTITION_INTERNAL_TRUSTED_STORAGE)]
        Some(Service::InternalTrustedStorage) => {
            services.its(hermes_psa::abi::NONSECURE_CLIENT_ID, function, ins_used, outs_used)
        }
        #[cfg(CONFIG_TFM_PARTITION_PROTECTED_STORAGE)]
        Some(Service::ProtectedStorage) => services.ps(function, ins_used, outs_used),
        #[cfg(CONFIG_TFM_PARTITION_INITIAL_ATTESTATION)]
        Some(Service::InitialAttestation) => {
            services.attest(hermes_psa::abi::NONSECURE_CLIENT_ID, function, ins_used, outs_used)
        }
        _ => Err(Status::CONNECTION_REFUSED),
    };
    let written = match result {
        Ok(written) => written,
        Err(status) => return status,
    };
    for (i, vector) in outs.iter().enumerate().take(control.outs) {
        let n = written[i].min(out_lens[i]);
        copy_out(vector.base as usize, &outs_used[i][..n]);
        copy_out(out_vec + i * size_of::<IoVec>() + 4, &(n as u32).to_le_bytes());
    }
    Status::SUCCESS
}
