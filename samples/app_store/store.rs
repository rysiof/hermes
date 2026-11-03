//! The store: reads a manifest from a directory, starts what it lists from the files beside it,
//! restarts apps that crash for as long as their manifest allows, replaces a service with a newer
//! version while an app is using it, and unloads it all at the end, leaving the heap as it found it.

use crate::protocol::{self, MAX_REPLY, MAX_REQUEST, Request, Status};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use hermes::json::{Event, Reader};
use hermes::loader::{self, Kind, ModuleId};
use hermes::thread::{ThreadEnd, sleep};
use hermes::{fs, ipc, mem, println};

/// One thing the manifest lists.
struct Package {
    name: String,
    file: String,
    kind: Kind,
    /// Started with the rest, rather than later on by name.
    at_start: bool,
    restarts: u32,
    restarted: u32,
    /// The service this is a newer version of.
    replaces: Option<String>,
    running: Option<ModuleId>,
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::App => "an app",
        Kind::Service => "a service",
        Kind::Driver => "a driver",
    }
}

/// What's wrong with a manifest.
enum ManifestError {
    NotJson,
    /// A package with something missing, or that isn't what it should be.
    BadPackage(&'static str),
}

impl core::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Self::NotJson => f.write_str("it isn't JSON, or not the JSON of a manifest"),
            Self::BadPackage(what) => write!(f, "it has {}", what),
        }
    }
}

fn read_manifest(text: &str) -> Vec<Package> {
    parse_manifest(text).unwrap_or_else(|error| panic!("the manifest won't do: {}", error))
}

fn next<'a>(reader: &mut Reader<'a>) -> Result<Event<'a>, ManifestError> {
    reader
        .next_event()
        .map_err(|_| ManifestError::NotJson)?
        .ok_or(ManifestError::NotJson)
}

fn skip_value(reader: &mut Reader) -> Result<(), ManifestError> {
    let value = next(reader)?;
    reader.skip(value).map_err(|_| ManifestError::NotJson)
}

fn string(reader: &mut Reader) -> Result<String, ManifestError> {
    let mut buffer = [0; 64];
    match next(reader)? {
        Event::Str(text) => Ok(text.unescape(&mut buffer).map_err(|_| ManifestError::NotJson)?.into()),
        _ => Err(ManifestError::BadPackage("a string that isn't one")),
    }
}

/// Reads `{"packages": [{"name": ..., "file": ..., "kind": "app" | "service", "start": bool, "restarts": n,
/// "replaces": name}, ...]}`, of which only the name, file and kind have to be there.
fn parse_manifest(text: &str) -> Result<Vec<Package>, ManifestError> {
    let mut reader = Reader::new(text);
    if next(&mut reader)? != Event::ObjectStart {
        return Err(ManifestError::NotJson);
    }
    let mut packages = Vec::new();
    loop {
        match next(&mut reader)? {
            Event::Key(key) if key.eq_str("packages") => {}
            Event::Key(_) => {
                skip_value(&mut reader)?;
                continue;
            }
            Event::ObjectEnd => return Ok(packages),
            _ => return Err(ManifestError::NotJson),
        }
        if next(&mut reader)? != Event::ArrayStart {
            return Err(ManifestError::BadPackage("packages that aren't a list"));
        }
        loop {
            match next(&mut reader)? {
                Event::ArrayEnd => break,
                Event::ObjectStart => packages.push(parse_package(&mut reader)?),
                _ => return Err(ManifestError::BadPackage("a package that isn't an object")),
            }
        }
    }
}

fn parse_package(reader: &mut Reader) -> Result<Package, ManifestError> {
    let (mut name, mut file, mut kind) = (None, None, None);
    let mut package = Package {
        name: String::new(),
        file: String::new(),
        kind: Kind::App,
        at_start: true,
        restarts: 0,
        restarted: 0,
        replaces: None,
        running: None,
    };
    loop {
        let key = match next(reader)? {
            Event::Key(key) => key,
            Event::ObjectEnd => break,
            _ => return Err(ManifestError::NotJson),
        };
        if key.eq_str("name") {
            name = Some(string(reader)?);
        } else if key.eq_str("file") {
            file = Some(string(reader)?);
        } else if key.eq_str("replaces") {
            package.replaces = Some(string(reader)?);
        } else if key.eq_str("kind") {
            kind = Some(match string(reader)?.as_str() {
                "app" => Kind::App,
                "service" => Kind::Service,
                _ => return Err(ManifestError::BadPackage("a kind that's neither an app nor a service")),
            });
        } else if key.eq_str("start") {
            package.at_start = match next(reader)? {
                Event::Bool(start) => start,
                _ => return Err(ManifestError::BadPackage("a start that's neither true nor false")),
            };
        } else if key.eq_str("restarts") {
            package.restarts = match next(reader)? {
                Event::Number(number) => number
                    .as_u64()
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(ManifestError::BadPackage("restarts"))?,
                _ => return Err(ManifestError::BadPackage("restarts that aren't a number")),
            };
        } else {
            skip_value(reader)?;
        }
    }
    package.name = name.ok_or(ManifestError::BadPackage("no name"))?;
    package.file = file.ok_or(ManifestError::BadPackage("no file"))?;
    package.kind = kind.ok_or(ManifestError::BadPackage("no kind"))?;
    Ok(package)
}

/// Asks the key-value service from here, waiting for it to be there if it's being replaced.
fn kv(request: Request, reply: &mut [u8; MAX_REPLY]) -> usize {
    let mut bytes = [0; MAX_REQUEST];
    let len = request.encode(&mut bytes);
    loop {
        match ipc::call(protocol::SERVICE, &bytes[..len], reply) {
            Ok(answer) => return answer,
            Err(_) => sleep(1),
        }
    }
}

fn kv_value(request: Request) -> Result<u32, Status> {
    let mut reply = [0; MAX_REPLY];
    let len = kv(request, &mut reply);
    protocol::decode_value(&reply[..len])
}

struct Store {
    directory: &'static str,
    packages: Vec<Package>,
}

impl Store {
    fn package(&mut self, name: &str) -> &mut Package {
        self.packages
            .iter_mut()
            .find(|p| p.name == name)
            .expect("the manifest lists it")
    }

    /// Loads a package from its file, which has to be what the manifest says it is.
    fn start(&mut self, name: &str) {
        let directory = self.directory;
        let package = self.package(name);
        let path = format!("{}/{}", directory, package.file);
        let image = fs::read(&path).unwrap_or_else(|error| panic!("{} won't read: {:?}", path, error));
        let module = loader::load(&image).unwrap_or_else(|error| panic!("{} won't load: {:?}", path, error));
        drop(image);
        let (kind, _, _) = loader::info(module).unwrap();
        assert!(kind == package.kind, "{} isn't {}", path, kind_name(package.kind));
        println!("started {}, {}, from {}", package.name, kind_name(kind), path);
        package.running = Some(module);
    }

    /// Replaces a service with a newer version, keeping what it holds. The old one is frozen first, so
    /// that what's copied out is all of it, and what's copied in is added, so that whatever an app does
    /// to the new one meanwhile counts as well.
    fn upgrade(&mut self, new: &str) {
        let old = self.package(new).replaces.clone().unwrap();
        println!("replacing {} with {}", old, new);
        assert_eq!(kv_value(Request::Freeze), Ok(0));
        let mut reply = [0; MAX_REPLY];
        let len = kv(Request::Dump, &mut reply);
        let held: Vec<(String, u32)> = protocol::decode_dump(&reply[..len])
            .map(|(k, v)| (k.into(), v))
            .collect();
        loader::unload(self.package(&old).running.take().unwrap()).unwrap();
        println!("{} unloaded, with {} keys copied out", old, held.len());
        self.start(new);
        for (key, value) in &held {
            kv_value(Request::Add(key, *value)).unwrap();
        }
        println!("{} keys copied into {}", held.len(), new);
    }

    /// Waits for every app that's running to end, restarting those that crash while they may, and
    /// replacing services along the way once `upgrade_when` says so.
    fn supervise(&mut self, mut upgrade_when: impl FnMut() -> bool) {
        let mut upgraded = false;
        loop {
            let mut running = 0;
            for index in 0..self.packages.len() {
                let package = &mut self.packages[index];
                let Some(module) = package.running.filter(|_| package.kind == Kind::App) else {
                    continue;
                };
                let Some(end) = loader::end_of(module) else {
                    running += 1;
                    continue;
                };
                loader::unload(package.running.take().unwrap()).unwrap();
                let name = package.name.clone();
                match end {
                    ThreadEnd::Exited(0) => println!("{} finished", name),
                    _ if package.restarts > 0 => {
                        package.restarts -= 1;
                        package.restarted += 1;
                        println!(
                            "{} crashed, {}; restarting it, {} restarts left",
                            name,
                            describe(end),
                            package.restarts
                        );
                        self.start(&name);
                        running += 1;
                    }
                    _ => println!("{} crashed, {}, and stays down", name, describe(end)),
                }
            }
            if !upgraded && upgrade_when() {
                let newer: Vec<String> = self
                    .packages
                    .iter()
                    .filter(|p| p.replaces.is_some())
                    .map(|p| p.name.clone())
                    .collect();
                for new in newer {
                    self.upgrade(&new);
                }
                upgraded = true;
            }
            if running == 0 {
                return;
            }
            sleep(1);
        }
    }
}

fn describe(end: ThreadEnd) -> String {
    match end {
        ThreadEnd::Exited(hermes::user::EXIT_PANIC) => "by panicking".into(),
        ThreadEnd::Exited(code) => format!("exiting with {}", code),
        ThreadEnd::Faulted { cause, address } => format!("faulting, cause {:#x} at {:#x}", cause, address),
        ThreadEnd::Killed => "killed".into(),
    }
}

/// Puts the packages `manifest` lists in `directory`, with the manifest, from the copies built into
/// the image. They could as well have come over a network, and from here on it's the files that count.
#[allow(dead_code)] // `sd.rs` has nothing to install.
pub fn install(directory: &str, manifest: &str) {
    fs::create_dir(directory).unwrap();
    let packages = read_manifest(manifest);
    for package in &packages {
        let image = loader::embedded(&package.name).expect("the image has a copy of everything it installs");
        fs::write(&format!("{}/{}", directory, package.file), image).unwrap();
    }
    fs::write(&format!("{}/APPS.JSN", directory), manifest.as_bytes()).unwrap();
    println!("installed {} packages in {}", packages.len(), directory);
}

/// Runs the store from `directory`, which has the manifest in `APPS.JSN` and the packages it lists.
pub fn run(directory: &'static str) {
    println!("{} holds:", directory);
    for entry in fs::read_dir(directory).unwrap() {
        println!("  {:12} {:6} bytes", entry.name(), entry.size);
    }
    let manifest = fs::read(&format!("{}/APPS.JSN", directory)).unwrap();
    let text = core::str::from_utf8(&manifest).expect("a manifest is text");
    let mut store = Store {
        directory,
        packages: read_manifest(text),
    };
    drop(manifest);
    println!("the manifest lists {} packages", store.packages.len());
    // From here, as what the filesystem keeps once it's been used isn't the store's to give back, and
    // the list of packages stays until the end.
    let heap_before = mem::stats().free_bytes;

    // Services first, so that apps find them, though they'd wait for them anyway.
    for kind in [Kind::Service, Kind::App] {
        let names: Vec<String> = store
            .packages
            .iter()
            .filter(|p| p.at_start && p.kind == kind)
            .map(|p| p.name.clone())
            .collect();
        for name in names {
            store.start(&name);
        }
    }
    // Replaced once the counter's well under way, but not done.
    store.supervise(|| kv_value(Request::Get("visits")).is_ok_and(|visits| visits >= 5));
    for package in store.packages.iter().filter(|p| p.restarted > 0) {
        println!("{} needed {} restart(s)", package.name, package.restarted);
    }

    let later: Vec<String> = store
        .packages
        .iter()
        .filter(|p| !p.at_start && p.replaces.is_none())
        .map(|p| p.name.clone())
        .collect();
    for name in later {
        store.start(&name);
    }
    store.supervise(|| false);

    let services: Vec<ModuleId> = store.packages.iter_mut().filter_map(|p| p.running.take()).collect();
    for module in services {
        loader::unload(module).unwrap();
    }
    let mut loaded = 0;
    loader::for_each(|_, _, _| loaded += 1);
    assert_eq!(loaded, 0);
    assert_eq!(mem::stats().free_bytes, heap_before, "something wasn't given back");
    println!("everything unloaded, and the heap is as it was");
}
