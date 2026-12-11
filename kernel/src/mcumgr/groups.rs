//! MCUmgr's file, settings, statistics and shell groups, on the kernel's file system, settings, telemetry and
//! shell: `hermes_dfu::groups` has the protocol and its checks, and this is what they're about.

use hermes_dfu::groups::Handlers;
#[allow(unused_imports)]
use hermes_dfu::smp::Rc;

#[cfg(CONFIG_MCUMGR_GRP_FS)]
mod files {
    use crate::fs::{File, FsError, OpenOptions, SeekFrom};
    use hermes_dfu::groups::Files;
    use hermes_dfu::smp::Rc;

    fn rc(error: FsError) -> Rc {
        match error {
            FsError::NotFound => Rc::NoEntry,
            FsError::NoSpace => Rc::NoMemory,
            FsError::InvalidName | FsError::IsADirectory | FsError::NotADirectory => Rc::Invalid,
            _ => Rc::Unknown,
        }
    }

    /// The file the last request was about, kept open for the next, as Zephyr's file group does: an upload or a
    /// download in pieces doesn't open its file again for each.
    pub(super) struct KernelFiles {
        pub(super) open: Option<(File, [u8; hermes_dfu::groups::PATH_LEN], usize)>,
    }

    impl KernelFiles {
        fn file(&mut self, path: &str, write: bool, fresh: bool) -> Result<&mut File, Rc> {
            let same = self
                .open
                .as_ref()
                .is_some_and(|(_, name, length)| &name[..*length] == path.as_bytes());
            if !same || fresh {
                self.open = None;
                let options = if fresh {
                    OpenOptions {
                        read: true,
                        write: true,
                        create: true,
                        truncate: true,
                        append: false,
                    }
                } else {
                    OpenOptions {
                        read: true,
                        write,
                        create: false,
                        truncate: false,
                        append: false,
                    }
                };
                let file = File::open(path, options).map_err(rc)?;
                let mut name = [0; hermes_dfu::groups::PATH_LEN];
                name[..path.len()].copy_from_slice(path.as_bytes());
                self.open = Some((file, name, path.len()));
            }
            Ok(&mut self.open.as_mut().expect("just opened").0)
        }
    }

    impl Files for KernelFiles {
        fn size(&mut self, path: &str) -> Result<usize, Rc> {
            if let Some((file, name, length)) = &self.open
                && &name[..*length] == path.as_bytes()
            {
                return Ok(file.size() as usize);
            }
            crate::fs::metadata(path).map(|m| m.size as usize).map_err(rc)
        }

        fn read(&mut self, path: &str, offset: usize, out: &mut [u8]) -> Result<usize, Rc> {
            let file = self.file(path, false, false)?;
            file.seek(SeekFrom::Start(offset as u32)).map_err(rc)?;
            let mut got = 0;
            while got < out.len() {
                match file.read(&mut out[got..]).map_err(rc)? {
                    0 => break,
                    n => got += n,
                }
            }
            Ok(got)
        }

        fn write(&mut self, path: &str, offset: usize, data: &[u8]) -> Result<(), Rc> {
            let file = self.file(path, true, offset == 0)?;
            file.seek(SeekFrom::Start(offset as u32)).map_err(rc)?;
            let mut done = 0;
            while done < data.len() {
                match file.write(&data[done..]).map_err(rc)? {
                    0 => return Err(Rc::NoMemory),
                    n => done += n,
                }
            }
            Ok(())
        }

        fn close(&mut self) {
            if let Some((file, _, _)) = self.open.take() {
                let _ = file.close();
            }
        }
    }
}

#[cfg(CONFIG_MCUMGR_GRP_SETTINGS)]
mod settings {
    use crate::settings::{self, SettingsError};
    use hermes_dfu::groups::Settings;
    use hermes_dfu::smp::Rc;

    fn rc(error: SettingsError) -> Rc {
        match error {
            SettingsError::BadKey => Rc::Invalid,
            SettingsError::NotFound => Rc::NoEntry,
            SettingsError::ValueTooLong | SettingsError::BufferTooSmall(_) => Rc::TooBig,
            SettingsError::NoSpace => Rc::NoMemory,
            _ => Rc::Unknown,
        }
    }

    pub(super) struct KernelSettings;

    impl Settings for KernelSettings {
        fn get(&mut self, name: &str, out: &mut [u8]) -> Result<usize, Rc> {
            settings::read_one(name, out).map_err(rc)
        }
        fn set(&mut self, name: &str, value: &[u8]) -> Result<(), Rc> {
            settings::save_one(name, value).map_err(rc)
        }
        fn delete(&mut self, name: &str) -> Result<(), Rc> {
            settings::delete(name).map_err(rc)
        }
        fn commit(&mut self) -> Result<(), Rc> {
            settings::commit().map_err(rc)
        }
        fn load(&mut self) -> Result<(), Rc> {
            settings::load().map_err(rc)
        }
        fn save(&mut self) -> Result<(), Rc> {
            settings::save().map_err(rc)
        }
    }
}

#[cfg(CONFIG_MCUMGR_GRP_STAT)]
mod stats {
    use hermes_dfu::groups::Stats;
    use hermes_dfu::smp::Rc;

    /// Telemetry's statistics, `group.field`, by group: Zephyr's stats groups are its `stats_group!`s here.
    pub(super) struct KernelStats;

    /// The most groups listed.
    const GROUPS: usize = 32;
    const NAME: usize = 24;

    impl Stats for KernelStats {
        fn groups(&mut self, each: &mut dyn FnMut(&str)) {
            let mut seen = [([0u8; NAME], 0usize); GROUPS];
            let mut count = 0;
            crate::telemetry::read_entries(0, |reading| {
                let Some((group, _)) = core::str::from_utf8(reading.name.as_bytes())
                    .unwrap_or("")
                    .split_once('.')
                else {
                    return true;
                };
                if group.len() > NAME || seen[..count].iter().any(|(n, l)| &n[..*l] == group.as_bytes()) {
                    return true;
                }
                if count < GROUPS {
                    seen[count].0[..group.len()].copy_from_slice(group.as_bytes());
                    seen[count].1 = group.len();
                    count += 1;
                    each(group);
                }
                true
            });
        }

        fn fields(&mut self, group: &str, each: &mut dyn FnMut(&str, u64)) -> Result<(), Rc> {
            let mut found = false;
            crate::telemetry::read_entries(0, |reading| {
                if let Some((g, field)) = core::str::from_utf8(reading.name.as_bytes())
                    .unwrap_or("")
                    .split_once('.')
                    && g == group
                {
                    found = true;
                    each(field, reading.value);
                }
                true
            });
            if found { Ok(()) } else { Err(Rc::NoEntry) }
        }
    }
}

/// What a command printed, as much as `CONFIG_SHELL_BACKEND_DUMMY_BUF_SIZE` keeps.
#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
const SHELL_OUTPUT: usize = hermes_config::SHELL_BACKEND_DUMMY_BUF_SIZE as usize;

#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
struct KernelShell<'a>(&'a mut [u8; SHELL_OUTPUT]);

#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
impl hermes_dfu::groups::Shell for KernelShell<'_> {
    fn exec(&mut self, argv: &[&str]) -> (&[u8], i32) {
        let (length, ret) = crate::shell::exec(argv, self.0);
        (&self.0[..length], ret)
    }
}

/// What lasts between requests: an upload under way, and the file it's in.
pub(super) struct GroupsState {
    state: hermes_dfu::groups::State,
    #[cfg(CONFIG_MCUMGR_GRP_FS)]
    files: files::KernelFiles,
    /// Where a command's output is copied, in the server's static state rather than on a stack.
    #[cfg(CONFIG_MCUMGR_GRP_SHELL)]
    shell_output: [u8; SHELL_OUTPUT],
}

impl GroupsState {
    pub(super) const fn new() -> Self {
        Self {
            state: hermes_dfu::groups::State::new(),
            #[cfg(CONFIG_MCUMGR_GRP_FS)]
            files: files::KernelFiles { open: None },
            #[cfg(CONFIG_MCUMGR_GRP_SHELL)]
            shell_output: [0; SHELL_OUTPUT],
        }
    }

    pub(super) fn handle(&mut self, request: &[u8], response: &mut [u8]) -> (usize, hermes_dfu::mgmt::Action) {
        #[cfg(CONFIG_MCUMGR_GRP_SETTINGS)]
        let mut settings = settings::KernelSettings;
        #[cfg(CONFIG_MCUMGR_GRP_STAT)]
        let mut stats = stats::KernelStats;
        #[cfg(CONFIG_MCUMGR_GRP_SHELL)]
        let mut shell = KernelShell(&mut self.shell_output);
        let mut handlers = Handlers {
            #[cfg(CONFIG_MCUMGR_GRP_FS)]
            files: Some(&mut self.files),
            #[cfg(not(CONFIG_MCUMGR_GRP_FS))]
            files: None,
            #[cfg(CONFIG_MCUMGR_GRP_SETTINGS)]
            settings: Some(&mut settings),
            #[cfg(not(CONFIG_MCUMGR_GRP_SETTINGS))]
            settings: None,
            #[cfg(CONFIG_MCUMGR_GRP_STAT)]
            stats: Some(&mut stats),
            #[cfg(not(CONFIG_MCUMGR_GRP_STAT))]
            stats: None,
            #[cfg(CONFIG_MCUMGR_GRP_SHELL)]
            shell: Some(&mut shell),
            #[cfg(not(CONFIG_MCUMGR_GRP_SHELL))]
            shell: None,
        };
        let state = &mut self.state;
        hermes_dfu::mgmt::answer(request, response, |header, payload, out, _| {
            state.dispatch(&mut handlers, header, payload, out)
        })
    }
}
