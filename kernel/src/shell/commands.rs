//! The commands that come with the shell, each only if what it's about is in the image.

use super::{Shell, help_for};
use core::fmt::Write;

/// There's nothing a command can do if the console fails, and it can't.
macro_rules! say {
    ($shell:expr, $($arg:tt)*) => {
        let _ = writeln!($shell, $($arg)*);
    };
}

fn help(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    use hermes_kcore::shell::command::{self, Lookup};
    match command::lookup(super::table(), args) {
        Lookup::Unknown(at) => {
            say!(shell, "no such command: {}. See `help`.", args[at]);
            Ok(())
        }
        Lookup::Run(_, from) => help_for(shell, &args[..from]),
        _ => help_for(shell, args),
    }
}

crate::shell_cmd!(
    "help",
    usage = "[command...]",
    args = 0..=8,
    help = "Says what there is",
    handler = help
);

#[cfg(CONFIG_SHELL_CMD_KERNEL)]
mod kernel {
    use super::*;
    use crate::thread::{self, ThreadStatus};

    crate::shell_group!("kernel", help = "Threads, time and memory");

    fn threads(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        say!(shell, "  id  state    prio");
        for index in 0..hermes_config::MAX_THREADS as usize {
            let Some(info) = thread::info(index) else {
                continue;
            };
            let state = match info.status {
                ThreadStatus::Ready => "ready",
                ThreadStatus::Blocked => "blocked",
                ThreadStatus::Exited => "exited",
                ThreadStatus::Suspended => "suspend",
            };
            let this = if info.is_current { "  <- this one" } else { "" };
            say!(shell, "{:>4}  {:<7}  {:>4}{}", index, state, info.priority, this);
            #[cfg(CONFIG_THREAD_NAME)]
            if let Some(name) = thread::name(hermes_kcore::ThreadId(index as u16)) {
                say!(shell, "      name: {}", name.as_str());
            }
            #[cfg(all(CONFIG_INIT_STACKS, CONFIG_THREAD_STACK_INFO))]
            if let (Some(info), Some(unused)) = (
                thread::stack_info(hermes_kcore::ThreadId(index as u16)),
                thread::stack_unused(hermes_kcore::ThreadId(index as u16)),
            ) {
                say!(shell, "      stack: {} of {} used", info.size - unused, info.size);
            }
        }
        Ok(())
    }

    crate::shell_cmd!("kernel threads", help = "Lists threads", handler = threads);

    fn uptime(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        say!(shell, "uptime: {} ms", crate::time::uptime_millis());
        Ok(())
    }

    crate::shell_cmd!("kernel uptime", help = "Time since boot", handler = uptime);

    #[cfg(CONFIG_HEAP)]
    fn heap(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        let stats = crate::mem::stats();
        say!(shell, "capacity:    {}", stats.capacity);
        say!(shell, "free:        {}", stats.free_bytes);
        say!(shell, "allocated:   {}", stats.allocated_bytes);
        say!(shell, "peak:        {}", stats.peak_allocated_bytes);
        say!(shell, "allocations: {}", stats.allocations);
        say!(shell, "largest:     {}", stats.largest_free);
        Ok(())
    }

    #[cfg(CONFIG_HEAP)]
    crate::shell_cmd!("kernel heap", help = "How the heap stands", handler = heap);

    #[cfg(CONFIG_SHELL_CMD_REBOOT)]
    fn reboot_warm(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        crate::boot::sys_reboot(crate::ResetKind::Warm)
    }

    #[cfg(CONFIG_SHELL_CMD_REBOOT)]
    fn reboot_cold(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        crate::boot::sys_reboot(crate::ResetKind::Cold)
    }

    #[cfg(CONFIG_SHELL_CMD_REBOOT)]
    crate::shell_cmd!(
        "kernel reboot warm",
        help = "Resets, keeping retained RAM",
        handler = reboot_warm
    );
    #[cfg(CONFIG_SHELL_CMD_REBOOT)]
    crate::shell_cmd!(
        "kernel reboot cold",
        help = "Resets, as if the power went",
        handler = reboot_cold
    );
    #[cfg(CONFIG_SHELL_CMD_REBOOT)]
    crate::shell_group!("kernel reboot", help = "Resets the machine");
}

#[cfg(CONFIG_SHELL_CMD_IRQ)]
mod irq {
    use super::*;

    crate::shell_group!("irq", help = "Interrupts");

    fn stats(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        say!(shell, "line  count  unclaimed");
        for line in 0..hermes_config::NUM_IRQS {
            let count = crate::telemetry::irq_count(line);
            if count != 0 {
                say!(
                    shell,
                    "{:>4}  {:>5}  {:>9}",
                    line,
                    count,
                    crate::irq::unclaimed_count(line)
                );
            }
        }
        Ok(())
    }

    crate::shell_cmd!("irq stats", help = "Interrupts by line, since boot", handler = stats);
}

#[cfg(CONFIG_SHELL_CMD_DEVICE)]
mod device {
    use super::*;
    use crate::device::{self, Device};

    crate::shell_group!("device", help = "Devices and their power");

    fn name(device: &Device) -> &'static str {
        device.identity.labels.first().copied().unwrap_or_else(|| device.path())
    }

    /// In devicetree order, as the section isn't in any.
    fn next_after(ordinal: Option<u32>) -> Option<&'static Device> {
        device::all()
            .filter(|d| ordinal.is_none_or(|ordinal| d.identity.ordinal > ordinal))
            .min_by_key(|d| d.identity.ordinal)
    }

    fn list(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        let mut after = None;
        while let Some(device) = next_after(after) {
            after = Some(device.identity.ordinal);
            #[cfg(CONFIG_PM)]
            say!(
                shell,
                "{}: {:?}, {:?}",
                name(device),
                device.status(),
                crate::pm::device::state(device)
            );
            #[cfg(not(CONFIG_PM))]
            say!(shell, "{}: {:?}", name(device), device.status());
        }
        Ok(())
    }

    crate::shell_cmd!("device list", help = "Lists devices", handler = list);

    #[cfg(CONFIG_PM)]
    fn with_device(
        shell: &mut Shell,
        wanted: &str,
        action: fn(&'static Device) -> Result<(), crate::pm::PmError>,
        done: &str,
    ) -> Result<(), i32> {
        let Some(device) = device::get(wanted) else {
            say!(shell, "no such device: {}", wanted);
            return Err(1);
        };
        match action(device) {
            Ok(()) => {
                say!(shell, "{}: {}", name(device), done);
                Ok(())
            }
            Err(error) => {
                say!(shell, "{}: {:?}", name(device), error);
                Err(2)
            }
        }
    }

    #[cfg(CONFIG_PM)]
    fn suspend(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        with_device(shell, args[0], crate::pm::device::suspend, "suspended")
    }

    #[cfg(CONFIG_PM)]
    fn resume(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        with_device(shell, args[0], crate::pm::device::resume, "resumed")
    }

    #[cfg(CONFIG_PM)]
    crate::shell_cmd!(
        "device suspend",
        usage = "<device>",
        args = 1..=1,
        help = "Suspends a device",
        handler = suspend
    );
    #[cfg(CONFIG_PM)]
    crate::shell_cmd!(
        "device resume",
        usage = "<device>",
        args = 1..=1,
        help = "Resumes a device",
        handler = resume
    );
}

#[cfg(CONFIG_SHELL_CMD_PM)]
mod pm {
    use super::*;
    use crate::pm::{policy, system};

    crate::shell_group!("pm", help = "System power");

    fn state(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        say!(shell, "now: {:?}", system::state());
        for info in policy::states() {
            let locked = if policy::is_locked(info.state) { ", locked" } else { "" };
            say!(
                shell,
                "{:?}: at least {} us, {} us to leave{}",
                info.state,
                info.min_residency_us,
                info.exit_latency_us,
                locked
            );
        }
        Ok(())
    }

    crate::shell_cmd!("pm state", help = "The power state, and what could be", handler = state);
}

#[cfg(CONFIG_SHELL_CMD_LOG)]
mod log {
    use super::*;
    use crate::log::{self, Threshold};

    crate::shell_group!("log", help = "Logging");

    fn threshold(name: &str) -> Option<Threshold> {
        match name {
            "off" => Some(Threshold::Off),
            "err" => Some(Threshold::Error),
            "wrn" => Some(Threshold::Warn),
            "inf" => Some(Threshold::Info),
            "dbg" => Some(Threshold::Debug),
            _ => None,
        }
    }

    fn level(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        match args {
            [] => {
                for module in log::all_modules() {
                    say!(shell, "{}: {:?}", module.name(), module.level());
                }
                Ok(())
            }
            [module] => match log::level(module) {
                Some(level) => {
                    say!(shell, "{}: {:?}", module, level);
                    Ok(())
                }
                None => {
                    say!(shell, "no such module: {}", module);
                    Err(1)
                }
            },
            [module, wanted, ..] => {
                let Some(wanted) = threshold(wanted) else {
                    say!(shell, "levels are off, err, wrn, inf and dbg");
                    return Err(2);
                };
                match log::set_level(module, wanted) {
                    Some(level) => {
                        say!(shell, "{}: {:?}", module, level);
                        Ok(())
                    }
                    None => {
                        say!(shell, "no such module: {}", module);
                        Err(1)
                    }
                }
            }
        }
    }

    crate::shell_cmd!(
        "log level",
        usage = "[module [off|err|wrn|inf|dbg]]",
        args = 0..=2,
        help = "Shows or sets how verbose modules are",
        handler = level
    );
}

#[cfg(CONFIG_SHELL_CMD_TELEMETRY)]
mod telemetry {
    use super::*;

    crate::shell_group!("telemetry", help = "Statistics");

    fn dump(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        crate::telemetry::read_entries(0, |reading| {
            shell.write_untrusted(reading.name.as_bytes());
            say!(shell, " = {}", reading.value);
            true
        });
        Ok(())
    }

    crate::shell_cmd!("telemetry dump", help = "Prints every statistic", handler = dump);
}

#[cfg(CONFIG_SHELL_CMD_FS)]
mod fs {
    extern crate alloc;

    use super::*;
    use crate::fs::{self, FsError, OpenOptions};

    crate::shell_group!("fs", help = "Files");

    fn check<T>(shell: &mut Shell, path: &str, result: Result<T, FsError>) -> Result<T, i32> {
        result.map_err(|error| {
            say!(shell, "{}: {:?}", path, error);
            1
        })
    }

    fn ls(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        let entries = check(shell, args[0], fs::read_dir(args[0]))?;
        for entry in entries {
            // A name on a disk is whatever the disk says it is.
            shell.write_untrusted(entry.name().as_bytes());
            if entry.is_dir {
                say!(shell, "/");
            } else {
                say!(shell, "  {}", entry.size);
            }
        }
        Ok(())
    }

    crate::shell_cmd!(
        "fs ls",
        usage = "<directory>",
        args = 1..=1,
        help = "Lists a directory",
        handler = ls
    );

    fn cat(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        let mut file = check(shell, args[0], fs::File::open(args[0], OpenOptions::READ))?;
        let mut chunk = [0; 128];
        let mut last = b'\n';
        loop {
            let count = check(shell, args[0], file.read(&mut chunk))?;
            if count == 0 {
                break;
            }
            last = chunk[count - 1];
            shell.write_untrusted(&chunk[..count]);
        }
        if last != b'\n' {
            shell.write_untrusted(b"\n");
        }
        Ok(())
    }

    crate::shell_cmd!(
        "fs cat",
        usage = "<file>",
        args = 1..=1,
        help = "Prints a file",
        handler = cat
    );

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    fn write(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        let path = args[0];
        let mut text = alloc::vec::Vec::new();
        for (index, word) in args[1..].iter().enumerate() {
            if index > 0 {
                text.push(b' ');
            }
            text.extend_from_slice(word.as_bytes());
        }
        text.push(b'\n');
        check(shell, path, fs::write(path, &text))
    }

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    crate::shell_cmd!(
        "fs write",
        usage = "<file> <text...>",
        args = 2..=16,
        help = "Replaces a file with this text and a newline",
        handler = write
    );

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    fn rm(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        check(shell, args[0], fs::remove_file(args[0]))
    }

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    crate::shell_cmd!(
        "fs rm",
        usage = "<file>",
        args = 1..=1,
        help = "Removes a file",
        handler = rm
    );

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    fn mkdir(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        check(shell, args[0], fs::create_dir(args[0]))
    }

    #[cfg(CONFIG_SHELL_CMD_FS_WRITE)]
    crate::shell_cmd!(
        "fs mkdir",
        usage = "<directory>",
        args = 1..=1,
        help = "Makes a directory",
        handler = mkdir
    );
}

#[cfg(CONFIG_SHELL_CMD_MODULE)]
mod module {
    use super::*;
    use crate::loader;

    crate::shell_group!("module", help = "Loaded modules");

    fn list(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        loader::for_each(|name, kind, span| {
            say!(shell, "{}: {:?}, {} bytes", name, kind, span);
        });
        Ok(())
    }

    crate::shell_cmd!("module list", help = "Lists what's loaded", handler = list);

    #[cfg(CONFIG_SHELL_CMD_MODULE_LOAD)]
    fn load(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        #[cfg(CONFIG_FILE_SYSTEM)]
        if args[0].starts_with('/') {
            let image = match crate::fs::read(args[0]) {
                Ok(image) => image,
                Err(error) => {
                    say!(shell, "{}: {:?}", args[0], error);
                    return Err(1);
                }
            };
            return report(shell, args[0], loader::load(&image));
        }
        let Some(image) = loader::embedded(args[0]) else {
            say!(shell, "nothing embedded by that name: {}", args[0]);
            return Err(1);
        };
        report(shell, args[0], loader::load(image))
    }

    #[cfg(CONFIG_SHELL_CMD_MODULE_LOAD)]
    fn report(shell: &mut Shell, name: &str, result: Result<loader::ModuleId, loader::LoadError>) -> Result<(), i32> {
        match result {
            Ok(_) => {
                say!(shell, "{}: loaded", name);
                Ok(())
            }
            Err(error) => {
                say!(shell, "{}: {:?}", name, error);
                Err(2)
            }
        }
    }

    #[cfg(CONFIG_SHELL_CMD_MODULE_LOAD)]
    fn unload(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
        let Some(module) = loader::find(args[0]) else {
            say!(shell, "not loaded: {}", args[0]);
            return Err(1);
        };
        match loader::unload(module) {
            Ok(()) => {
                say!(shell, "{}: unloaded", args[0]);
                Ok(())
            }
            Err(error) => {
                say!(shell, "{}: {:?}", args[0], error);
                Err(2)
            }
        }
    }

    #[cfg(CONFIG_SHELL_CMD_MODULE_LOAD)]
    crate::shell_cmd!(
        "module load",
        usage = "<embedded name, or /file>",
        args = 1..=1,
        help = "Loads and starts a module. Nothing checks who built it.",
        handler = load
    );
    #[cfg(CONFIG_SHELL_CMD_MODULE_LOAD)]
    crate::shell_cmd!(
        "module unload",
        usage = "<name>",
        args = 1..=1,
        help = "Stops and frees a module",
        handler = unload
    );
}

#[cfg(CONFIG_SHELL_CMD_SERVICE)]
mod service {
    use super::*;

    crate::shell_group!("service", help = "Services");

    fn list(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        crate::ipc::for_each_service(|name| {
            shell.write_untrusted(name);
            shell.write_untrusted(b"\n");
        });
        Ok(())
    }

    crate::shell_cmd!("service list", help = "Lists services", handler = list);
}
