//! What a Windows program says about itself: which libraries it needs, and
//! whether Steam's copy protection is around it.
//!
//! Files are not trusted: every access is checked, and anything unexpected
//! means that nothing is known.

use crate::config::{Game, Runner};
use crate::exe_icon::{u16_at, u32_at};
use crate::host::Host;
use crate::launch;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// More than any real program has.
const MAX_LIBRARIES: u32 = 1000;

struct Section {
    name: [u8; 8],
    /// Where it is once Windows has loaded the program.
    address: u32,
    length: u32,
    /// Where it is in the file.
    place: u32,
}

struct Exe {
    file: File,
    is_64_bit: bool,
    /// Where the program starts.
    entry: u32,
    imports: u32,
    sections: Vec<Section>,
}

impl Exe {
    fn read(path: &Path) -> Option<Self> {
        // Anything else, such as a pipe, could block forever.
        if !path.metadata().ok()?.is_file() {
            return None;
        }
        let file = File::open(path).ok()?;
        let dos = part(&file, 0, 64)?;
        if !dos.starts_with(b"MZ") {
            return None;
        }
        let header = u32_at(&dos, 60)? as u64;
        let main = part(&file, header, 24)?;
        if !main.starts_with(b"PE\0\0") {
            return None;
        }
        let (count, optional) = (u16_at(&main, 6)?, u16_at(&main, 20)?);
        let settings = part(&file, header + 24, optional as usize)?;
        let (is_64_bit, list) = match u16_at(&settings, 0)? {
            0x10b => (false, 96),
            0x20b => (true, 112),
            _ => return None,
        };
        let table = part(&file, header + 24 + optional as u64, count as usize * 40)?;
        let mut sections = Vec::new();
        for section in table.as_chunks::<40>().0 {
            sections.push(Section {
                name: section[..8].try_into().ok()?,
                address: u32_at(section, 12)?,
                length: u32_at(section, 8)?.max(u32_at(section, 16)?),
                place: u32_at(section, 20)?,
            });
        }
        Some(Self {
            is_64_bit,
            entry: u32_at(&settings, 16)?,
            imports: u32_at(&settings, list + 8)?,
            sections,
            file,
        })
    }

    fn section(&self, address: u32) -> Option<&Section> {
        let holds = |s: &&Section| address.checked_sub(s.address).is_some_and(|o| o < s.length);
        self.sections.iter().find(holds)
    }

    /// Where something is in the file.
    fn place(&self, address: u32) -> Option<u64> {
        let section = self.section(address)?;
        Some(section.place as u64 + (address - section.address) as u64)
    }

    /// The libraries without which Windows doesn't start it. Those it only
    /// loads later, if at all, are not among them.
    fn libraries(&self) -> Option<Vec<String>> {
        let mut found = Vec::new();
        if self.imports == 0 {
            return Some(found);
        }
        let start = self.place(self.imports)?;
        for i in 0..MAX_LIBRARIES {
            let entry = part(&self.file, start + i as u64 * 20, 20)?;
            let name = u32_at(&entry, 12)?;
            if name == 0 {
                return Some(found);
            }
            let mut text = [0; 256];
            // Less than that may be left in the file.
            let length = self.file.read_at(&mut text, self.place(name)?).ok()?;
            let end = text[..length].iter().position(|b| *b == 0)?;
            found.push(std::str::from_utf8(&text[..end]).ok()?.to_lowercase());
        }
        None
    }
}

fn part(file: &File, start: u64, length: usize) -> Option<Vec<u8>> {
    let mut data = vec![0; length];
    file.read_exact_at(&mut data, start).ok()?;
    Some(data)
}

/// Whether Steam's copy protection is around this program. It adds a section
/// of its own, and the program starts there. Games can also ask for Steam in
/// other ways, which this can't know.
pub fn is_steam_protected(program: &Path) -> bool {
    let start = Exe::read(program).and_then(|e| Some(e.section(e.entry)?.name));
    start == Some(*b".bind\0\0\0")
}

/// The libraries that kept a game from starting, if that was the reason.
pub fn missing_libraries(host: &Host, game: &Game, status: ExitStatus) -> Vec<String> {
    /// Linux only keeps the last byte of 0xC0000135, "DLL not found". As games
    /// can end with the same number, only believe it if one is really missing.
    const NOT_FOUND: i32 = 0x35;
    let is_windows = matches!(game.runner, Runner::Wine | Runner::Proton);
    let Some(exe) = game.exe.as_ref().filter(|_| is_windows) else {
        return Vec::new();
    };
    if status.code() != Some(NOT_FOUND) {
        return Vec::new();
    }
    let exe = host.expand(exe);
    let mut folders: Vec<PathBuf> = exe.parent().map(PathBuf::from).into_iter().collect();
    folders.extend(game.dir.as_ref().map(|dir| host.expand(dir)));
    let windows = launch::prefix_dir(host, game).join("drive_c/windows");
    missing(&exe, &folders, &windows).unwrap_or_default()
}

fn missing(exe: &Path, folders: &[PathBuf], windows: &Path) -> Option<Vec<String>> {
    let main = Exe::read(exe)?;
    // In 64 bit prefixes, 32 bit programs have a folder of their own.
    let wow = windows.join("syswow64");
    let system = match !main.is_64_bit && wow.is_dir() {
        true => wow,
        false => windows.join("system32"),
    };
    let mut known: BTreeSet<String> = names(&system).into_keys().collect();
    if known.is_empty() {
        return None;
    }
    known.extend(names(windows).into_keys());
    // Several versions of the same library, each in its own folder.
    for folder in names(&windows.join("winsxs")).values() {
        known.extend(names(folder).into_keys());
    }
    let mut own = BTreeMap::new();
    for folder in folders.iter().rev() {
        own.extend(names(folder));
    }

    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    let mut todo = main.libraries()?;
    while let Some(mut name) = todo.pop() {
        if !name.contains('.') {
            name += ".dll";
        }
        // Those with these names are no files, but stand for others.
        let is_virtual = name.starts_with("api-ms-") || name.starts_with("ext-ms-");
        if is_virtual || !seen.insert(name.clone()) {
            continue;
        }
        if let Some(path) = own.get(&name) {
            // What the game brings along may need something, too.
            todo.extend(
                Exe::read(path)
                    .and_then(|e| e.libraries())
                    .unwrap_or_default(),
            );
        } else if !known.contains(&name) {
            missing.push(name);
        }
    }
    missing.sort();
    Some(missing)
}

/// What is in a folder. Windows doesn't tell upper and lower case apart.
fn names(folder: &Path) -> BTreeMap<String, PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let named = |e: std::fs::DirEntry| (e.file_name().to_string_lossy().to_lowercase(), e.path());
    entries.map(named).collect()
}

/// The component of winetricks that has this library.
pub fn component(library: &str) -> Option<&'static str> {
    let name = library.strip_suffix(".dll")?;
    // Such as "msvcp100" and "mfc100u".
    let visual_c = [
        "msvcp",
        "msvcr",
        "mfc",
        "atl",
        "vcomp",
        "vcruntime",
        "concrt",
    ];
    let version = visual_c.iter().find_map(|start| name.strip_prefix(start));
    let version = version.map(|v| v.split('_').next().unwrap_or(v).trim_end_matches('u'));
    match (name, version) {
        ("openal32", _) => Some("openal"),
        ("d3dcompiler_43", _) => Some("d3dcompiler_43"),
        ("d3dcompiler_47", _) => Some("d3dcompiler_47"),
        ("d3dx11_43", _) => Some("d3dx11_43"),
        ("physxloader", _) => Some("physx"),
        (_, Some("42")) => Some("vcrun6"),
        (_, Some("71")) => Some("vcrun2003"),
        (_, Some("80")) => Some("vcrun2005"),
        (_, Some("90")) => Some("vcrun2008"),
        (_, Some("100")) => Some("vcrun2010"),
        (_, Some("110")) => Some("vcrun2012"),
        (_, Some("120")) => Some("vcrun2013"),
        (_, Some("140")) => Some("vcrun2022"),
        _ if name.starts_with("d3dx9_") => Some("d3dx9"),
        _ if name.starts_with("d3dx10_") => Some("d3dx10"),
        _ => None,
    }
}

/// A 64 bit program with one section, which has everything.
#[cfg(test)]
pub(crate) fn sample(section: &str, libraries: &[&str]) -> Vec<u8> {
    const ADDRESS: u32 = 0x1000;
    let mut data = vec![0; (libraries.len() + 1) * 20];
    for (i, library) in libraries.iter().enumerate() {
        let name = ADDRESS + data.len() as u32;
        data[i * 20 + 12..i * 20 + 16].copy_from_slice(&name.to_le_bytes());
        data.extend(library.bytes().chain([0]));
    }
    let mut exe = vec![0; 64 + 24 + 240 + 40];
    exe[..2].copy_from_slice(b"MZ");
    exe[60] = 64;
    exe[64..68].copy_from_slice(b"PE\0\0");
    exe[70] = 1;
    exe[84] = 240;
    exe[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
    let table = 88 + 240;
    exe[table..table + section.len()].copy_from_slice(section.as_bytes());
    let (length, place) = (data.len() as u32, exe.len() as u32);
    for (at, number) in [
        (88 + 16, ADDRESS),
        (88 + 112 + 8, ADDRESS),
        (table + 8, length),
        (table + 12, ADDRESS),
        (table + 16, length),
        (table + 20, place),
    ] {
        exe[at..at + 4].copy_from_slice(&number.to_le_bytes());
    }
    exe.extend(data);
    exe
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn write(path: PathBuf, data: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn names_the_libraries_that_are_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), root.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let game = |runner: &str| {
            let text = format!("name='G'\nrunner='{runner}'\nexe='~/g/g.exe'\nprefix='~/p'");
            Game::parse("g", &text).unwrap()
        };
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        let find = |runner: &str, code| missing_libraries(&host, &game(runner), exit(code));

        let needs = [
            "KERNEL32.dll",
            "Own.dll",
            "OpenAL32.dll",
            "api-ms-win-x.dll",
            "MSVCR90",
        ];
        write(root.join("g/g.exe"), &sample(".text", &needs));
        write(
            root.join("g/own.DLL"),
            &sample(".text", &["other.dll", "own.dll"]),
        );
        // Nothing is known about a prefix that isn't there.
        assert!(find("proton", 53).is_empty());
        let windows = root.join("p/drive_c/windows");
        write(windows.join("system32/kernel32.dll"), b"");
        write(windows.join("winsxs/x86_vc90/msvcr90.dll"), b"");
        assert_eq!(find("proton", 53), ["openal32.dll", "other.dll"]);
        assert!(find("proton", 1).is_empty() && find("native", 53).is_empty());

        write(windows.join("system32/OpenAL32.dll"), b"");
        write(root.join("g/Other.dll"), b"not a library");
        // The game itself has ended with this number.
        assert!(find("proton", 53).is_empty());
    }

    #[test]
    fn recognizes_steams_copy_protection() {
        let tmp = tempfile::tempdir().unwrap();
        let check = |data: &[u8]| {
            let path = tmp.path().join("g.exe");
            write(path.clone(), data);
            is_steam_protected(&path)
        };
        let protected = sample(".bind", &["a.dll"]);
        assert!(check(&protected));
        assert!(!check(&sample(".text", &["a.dll"])));
        // It has the section, but starts elsewhere.
        let mut other = protected.clone();
        other[88 + 17] = 0x90;
        assert!(!check(&other));
        assert!(!is_steam_protected(tmp.path()));
        for length in 0..protected.len() {
            // Must not panic.
            check(&protected[..length]);
            let _ = Exe::read(&tmp.path().join("g.exe")).map(|e| e.libraries());
        }
    }

    #[test]
    fn knows_which_component_has_a_library() {
        for (library, verb) in [
            ("openal32.dll", Some("openal")),
            ("msvcp100.dll", Some("vcrun2010")),
            ("mfc90u.dll", Some("vcrun2008")),
            ("vcruntime140_1.dll", Some("vcrun2022")),
            ("d3dx9_43.dll", Some("d3dx9")),
            ("gameoverlay.dll", None),
        ] {
            assert_eq!(component(library), verb, "{library}");
        }
    }
}
