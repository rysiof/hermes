//! Encryption. What it is is in `hermes_kcore::crypto`, and it's virtio's device that does it.

pub use hermes_kcore::crypto::{Algorithm, Crypto, CryptoError, Direction, Session};

/// How to find a crypto device, by its class alone.
pub type CryptoRef = &'static dyn Crypto;

#[cfg(CONFIG_CRYPTO_VIRTIO)]
pub mod virtio {
    use super::*;
    use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
    use hermes_kcore::virtio::crypto::{MEMORY, VirtioCrypto};
    use hermes_kcore::virtio::{DEVICE_CRYPTO, VirtioError};

    pub struct Engine {
        device: TryLock<Option<VirtioCrypto<Transport, Memory>>>,
    }

    impl Engine {
        pub const fn new() -> Self {
            Self {
                device: TryLock::new(None),
            }
        }

        fn start(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), VirtioError> {
            let device = VirtioCrypto::new(find(DEVICE_CRYPTO)?, block.memory())?;
            *self.device.try_lock().ok_or(VirtioError::Full)? = Some(device);
            Ok(())
        }
    }

    impl Default for Engine {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Crypto for Engine {
        fn begin_session(
            &self,
            algorithm: Algorithm,
            direction: Direction,
            key: &[u8],
        ) -> Result<Session, CryptoError> {
            let mut device = self.device.try_lock().ok_or(CryptoError::Busy)?;
            device
                .as_mut()
                .ok_or(CryptoError::Device)?
                .begin_session(algorithm, direction, key)
        }

        fn end_session(&self, session: Session) -> Result<(), CryptoError> {
            let mut device = self.device.try_lock().ok_or(CryptoError::Busy)?;
            device.as_mut().ok_or(CryptoError::Device)?.end_session(session)
        }

        fn run(&self, session: &Session, iv: &[u8], input: &[u8], output: &mut [u8]) -> Result<(), CryptoError> {
            let mut device = self.device.try_lock().ok_or(CryptoError::Busy)?;
            device
                .as_mut()
                .ok_or(CryptoError::Device)?
                .run(session, iv, input, output)
        }
    }

    macro_rules! define_virtio_crypto {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_kcore::device::Device;

                static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
                pub static ENGINE: Engine = Engine::new();
                static API: CryptoRef = &ENGINE;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    ENGINE.start(&BLOCK).map_err(VirtioError::code)
                }

                hermes_kcore::device_define!(
                    pub DEVICE,
                    node = hermes_dt::nodes::$node,
                    level = PreKernel1,
                    init = init,
                    api = &API,
                );
            }
        };
    }

    hermes_dt::dt_foreach_okay_virtio_device20!(define_virtio_crypto);
}
