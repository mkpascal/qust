// Finding the code in a `.vst3`. A VST3 plugin is usually a bundle, a folder named `Name.vst3`,
// with the Windows binary at `Contents/x86_64-win/Name.vst3` and the Mac one at
// `Contents/MacOS/Name` (named by `CFBundleExecutable` in `Contents/Info.plist`); old Windows
// plugins are a single file. The user may pick the bundle (from the list of installed plugins),
// the file, or the binary inside the bundle (the file pickers walk into bundles like any folder):
// all of them mean the bundle.
//
// Each platform runs its own plugins only: a bundle made for the other one is named as such, and
// a binary is checked against the processor Qust runs on (its PE header on Windows: x64; its
// Mach-O header on macOS: arm64 or x86_64, or both for a universal binary).

use std::path::{Path, PathBuf};

pub const NOT_64_BIT: &str = "This is a 32-bit plugin. Qust works with 64-bit VST3 plugins.";
pub const ARM: &str = "This plugin is built for ARM processors. Qust works with 64-bit VST3 plugins for Intel and AMD.";
pub const NOT_VST3: &str = "This isn't a VST3 plugin.";
pub const MISSING: &str = "Couldn't find the plugin file. It may have been moved or uninstalled.";
pub const WINDOWS_ONLY: &str = "This is the Windows version of the plugin. On a Mac, Qust works with its macOS version.";
pub const MAC_ONLY: &str = "This is the Mac version of the plugin. On Windows, Qust works with its Windows version.";
pub const INTEL_ONLY: &str = "This plugin is built for Intel Macs only. On Apple silicon, Qust works with plugins built for it, or universal ones.";
pub const APPLE_SILICON_ONLY: &str = "This plugin is built for Apple silicon only. On an Intel Mac, Qust works with plugins built for Intel, or universal ones.";

/// A plugin's code: the `.vst3` remembered (a bundle or a file) and its binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub bundle: PathBuf,
    pub binary: PathBuf,
}

/// Which plugins are wanted: the platform's and the processor's Qust runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// 64-bit Windows on Intel or AMD.
    Windows,
    /// macOS on Apple silicon (arm64).
    MacArm,
    /// macOS on Intel (x86_64).
    MacIntel,
}

const HERE: Target = if cfg!(target_os = "macos") {
    if cfg!(target_arch = "aarch64") {
        Target::MacArm
    } else {
        Target::MacIntel
    }
} else {
    Target::Windows
};

impl Target {
    fn mac(self) -> bool {
        self != Target::Windows
    }
}

const WINDOWS_FOLDERS: [&str; 5] = ["x86_64-win", "x86-win", "arm64-win", "arm64ec-win", "arm64x-win"];

/// The name shown before the plugin has told its own: the file name without `.vst3`.
pub fn display_name(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    match name.len().checked_sub(5) {
        Some(cut) if name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".vst3") => name[..cut].to_string(),
        _ => name,
    }
}

fn is_vst3(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vst3"))
}

fn named(path: Option<&Path>, name: &str) -> bool {
    path.and_then(Path::file_name).is_some_and(|file| file.eq_ignore_ascii_case(name))
}

/// Where the code is, for a picked or remembered path.
pub fn locate(path: &Path) -> Result<Located, String> {
    locate_for(path, HERE)
}

fn locate_for(path: &Path, target: Target) -> Result<Located, String> {
    if path.is_dir() {
        let contents = path.join("Contents");
        let mac = contents.join("MacOS");
        let windows = WINDOWS_FOLDERS.iter().find_map(|architecture| binary_in(&contents.join(architecture), path).map(|binary| (*architecture, binary)));
        if target.mac() {
            if mac.is_dir() {
                return mac_binary(path).map(|binary| Located { bundle: path.to_path_buf(), binary }).ok_or_else(|| NOT_VST3.into());
            }
            if windows.is_some() {
                return Err(WINDOWS_ONLY.into());
            }
        } else {
            if let Some((architecture, binary)) = windows {
                return match architecture {
                    "x86_64-win" => Ok(Located { bundle: path.to_path_buf(), binary }),
                    "x86-win" => Err(NOT_64_BIT.into()),
                    _ => Err(ARM.into()),
                };
            }
            if mac.is_dir() {
                return Err(MAC_ONLY.into());
            }
        }
        return Err(if path.exists() { NOT_VST3.into() } else { MISSING.into() });
    }
    if !path.is_file() {
        return Err(MISSING.into());
    }
    let folder = path.parent();
    let contents = folder.and_then(Path::parent);
    let bundle = contents.and_then(Path::parent);
    let in_bundle = named(contents, "Contents") && bundle.is_some_and(is_vst3);
    // The Mac binary inside a bundle (it has no extension): the bundle.
    if in_bundle && named(folder, "MacOS") {
        let bundle = bundle.unwrap_or(path);
        return if target.mac() { Ok(Located { bundle: bundle.to_path_buf(), binary: path.to_path_buf() }) } else { Err(MAC_ONLY.into()) };
    }
    if !is_vst3(path) {
        return Err(NOT_VST3.into());
    }
    // A `.vst3` file is a Windows binary: a single-file plugin or the one inside a bundle.
    if target.mac() {
        return Err(match check_binary_for(path, target) {
            Err(error) if error == WINDOWS_ONLY => error,
            _ => NOT_VST3.into(),
        });
    }
    if in_bundle && named(folder, "x86-win") {
        return Err(NOT_64_BIT.into());
    }
    let bundle = if in_bundle { bundle.unwrap_or(path) } else { path };
    Ok(Located { bundle: bundle.to_path_buf(), binary: path.to_path_buf() })
}

// `Contents/<architecture>/<bundle name>.vst3`, or the only `.vst3` there.
fn binary_in(folder: &Path, bundle: &Path) -> Option<PathBuf> {
    let expected = folder.join(bundle.file_name()?);
    if expected.is_file() {
        return Some(expected);
    }
    let mut found = std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path()).filter(|path| path.is_file() && is_vst3(path));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

// `Contents/MacOS/<CFBundleExecutable>`, else the file named like the bundle, else the only file.
fn mac_binary(bundle: &Path) -> Option<PathBuf> {
    let folder = bundle.join("Contents").join("MacOS");
    let declared = std::fs::read(bundle.join("Contents").join("Info.plist")).ok().and_then(|plist| executable_in_plist(&String::from_utf8_lossy(&plist)));
    for name in declared.into_iter().chain(Some(display_name(bundle))) {
        let candidate = folder.join(&name);
        if !name.contains(['/', '\\']) && candidate.is_file() {
            return Some(candidate);
        }
    }
    let mut found = std::fs::read_dir(&folder).ok()?.flatten().map(|entry| entry.path()).filter(|path| path.is_file());
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

// `CFBundleExecutable` from an XML property list (bundles' Info.plist almost always is one).
fn executable_in_plist(plist: &str) -> Option<String> {
    let after = &plist[plist.find("<key>CFBundleExecutable</key>")? + "<key>CFBundleExecutable</key>".len()..];
    let start = after.find("<string>")? + "<string>".len();
    // Only whitespace between the key and its string.
    if !after[..start - "<string>".len()].trim().is_empty() {
        return None;
    }
    let value = &after[start..];
    let value = value[..value.find("</string>")?].trim();
    (!value.is_empty()).then(|| value.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">"))
}

/// Whether the binary can run in Qust here: Ok, or why not.
pub fn check_binary(binary: &Path) -> Result<(), String> {
    check_binary_for(binary, HERE)
}

const MH_MAGIC: u32 = 0xfeed_face;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const CPU_X86: u32 = 7;
const CPU_X86_64: u32 = 0x0100_0007;
const CPU_ARM64: u32 = 0x0100_000c;

fn check_binary_for(binary: &Path, target: Target) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(binary).map_err(|_| MISSING.to_string())?;
    let mut header = [0u8; 64];
    let length = file.read(&mut header).map_err(|_| NOT_VST3.to_string())?;
    if length >= 2 && &header[..2] == b"MZ" {
        if target.mac() {
            return Err(WINDOWS_ONLY.into());
        }
        if length < 64 {
            return Err(NOT_VST3.into());
        }
        let offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]);
        let mut pe = [0u8; 6];
        file.seek(SeekFrom::Start(offset as u64)).and_then(|_| file.read_exact(&mut pe)).map_err(|_| NOT_VST3.to_string())?;
        if &pe[..4] != b"PE\0\0" {
            return Err(NOT_VST3.into());
        }
        return match u16::from_le_bytes([pe[4], pe[5]]) {
            0x8664 => Ok(()),
            0x014c => Err(NOT_64_BIT.into()),
            0xaa64 | 0x01c4 => Err(ARM.into()),
            _ => Err(NOT_VST3.into()),
        };
    }
    if length < 8 {
        return Err(NOT_VST3.into());
    }
    let word = |at: usize, big: bool| {
        let bytes = [header[at], header[at + 1], header[at + 2], header[at + 3]];
        if big {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        }
    };
    // The processors the binary has code for.
    let cpus: Vec<u32> = match (word(0, false), word(0, true)) {
        (MH_MAGIC_64 | MH_MAGIC, _) => vec![word(4, false)],
        (_, magic @ (FAT_MAGIC | FAT_MAGIC_64)) => {
            let count = word(4, true) as usize;
            // Java class files share the magic: they'd have a count in the dozens.
            if count == 0 || count > 16 {
                return Err(NOT_VST3.into());
            }
            let size = if magic == FAT_MAGIC_64 { 32 } else { 20 };
            let mut table = vec![0u8; count * size];
            file.seek(SeekFrom::Start(8)).and_then(|_| file.read_exact(&mut table)).map_err(|_| NOT_VST3.to_string())?;
            table.chunks(size).map(|entry| u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]])).collect()
        }
        _ => return Err(NOT_VST3.into()),
    };
    let wanted = match target {
        Target::Windows => return Err(MAC_ONLY.into()),
        Target::MacArm => CPU_ARM64,
        Target::MacIntel => CPU_X86_64,
    };
    if cpus.contains(&wanted) {
        Ok(())
    } else if cpus.contains(&CPU_X86_64) {
        Err(INTEL_ONLY.into())
    } else if cpus.contains(&CPU_ARM64) {
        Err(APPLE_SILICON_ONLY.into())
    } else if cpus.contains(&CPU_X86) {
        Err(NOT_64_BIT.into())
    } else {
        Err(NOT_VST3.into())
    }
}

/// The folders VST3 plugins are installed in. On Windows `%CommonProgramFiles%\VST3` for
/// everyone, and `%LOCALAPPDATA%\Programs\Common\VST3` for one user; on macOS
/// `/Library/Audio/Plug-Ins/VST3` and `~/Library/Audio/Plug-Ins/VST3`.
pub fn standard_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if HERE.mac() {
        folders.push(PathBuf::from("/Library/Audio/Plug-Ins/VST3"));
        if let Some(home) = std::env::var_os("HOME") {
            folders.push(PathBuf::from(home).join("Library").join("Audio").join("Plug-Ins").join("VST3"));
        }
        return folders;
    }
    if let Some(common) = std::env::var_os("CommonProgramFiles") {
        folders.push(PathBuf::from(common).join("VST3"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        folders.push(PathBuf::from(local).join("Programs").join("Common").join("VST3"));
    }
    folders
}

/// The plugins installed in [`standard_folders`] (and in vendor folders inside them), by name.
/// Only names are read: nothing is loaded.
pub fn installed() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for folder in standard_folders() {
        scan(&folder, 0, &mut found);
    }
    found.sort_by_key(|path| display_name(path).to_lowercase());
    found.dedup();
    found
}

fn scan(folder: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for path in entries.flatten().map(|entry| entry.path()) {
        if is_vst3(&path) {
            found.push(path);
        } else if path.is_dir() && depth < 2 {
            scan(&path, depth + 1, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qust-vst-bundle-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // A PE header for `machine`.
    fn binary(path: &Path, machine: u16) {
        let mut data = vec![0u8; 128];
        data[..2].copy_from_slice(b"MZ");
        data[60..64].copy_from_slice(&64u32.to_le_bytes());
        data[64..68].copy_from_slice(b"PE\0\0");
        data[68..70].copy_from_slice(&machine.to_le_bytes());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    // A Mach-O header: thin for one processor, universal for several.
    fn mach_o(path: &Path, cpus: &[u32]) {
        let mut data = Vec::new();
        if let [cpu] = cpus {
            data.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
            data.extend_from_slice(&cpu.to_le_bytes());
        } else {
            data.extend_from_slice(&FAT_MAGIC.to_be_bytes());
            data.extend_from_slice(&(cpus.len() as u32).to_be_bytes());
            for cpu in cpus {
                data.extend_from_slice(&cpu.to_be_bytes());
                data.extend_from_slice(&[0u8; 16]);
            }
        }
        data.resize(data.len().max(128), 0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    fn plist(bundle: &Path, executable: &str) {
        let text = format!("<?xml version=\"1.0\"?>\n<plist version=\"1.0\"><dict>\n\t<key>CFBundleExecutable</key>\n\t<string>{executable}</string>\n</dict></plist>");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        std::fs::write(bundle.join("Contents").join("Info.plist"), text).unwrap();
    }

    #[test]
    fn names_drop_the_extension() {
        assert_eq!(display_name(Path::new(r"C:\VST3\Khot Broadcast.vst3")), "Khot Broadcast");
        assert_eq!(display_name(Path::new("EQ.VST3")), "EQ");
        assert_eq!(display_name(Path::new("plain")), "plain");
    }

    #[test]
    fn a_bundle_its_binary_and_a_single_file_all_locate() {
        let root = dir("locate");
        let bundle = root.join("Gain.vst3");
        let inside = bundle.join("Contents").join("x86_64-win").join("Gain.vst3");
        binary(&inside, 0x8664);
        let expected = Located { bundle: bundle.clone(), binary: inside.clone() };
        assert_eq!(locate_for(&bundle, Target::Windows), Ok(expected.clone()));
        assert_eq!(locate_for(&inside, Target::Windows), Ok(expected));
        assert_eq!(check_binary_for(&inside, Target::Windows), Ok(()));

        let single = root.join("Old.vst3");
        binary(&single, 0x8664);
        assert_eq!(locate_for(&single, Target::Windows), Ok(Located { bundle: single.clone(), binary: single }));
        assert_eq!(locate_for(&root.join("Gone.vst3"), Target::Windows), Err(MISSING.into()));
    }

    #[test]
    fn thirty_two_bit_and_arm_plugins_are_named() {
        let root = dir("bits");
        let old = root.join("Old.vst3");
        binary(&old.join("Contents").join("x86-win").join("Old.vst3"), 0x014c);
        assert_eq!(locate_for(&old, Target::Windows), Err(NOT_64_BIT.into()));
        let file = root.join("File32.vst3");
        binary(&file, 0x014c);
        assert_eq!(check_binary_for(&file, Target::Windows), Err(NOT_64_BIT.into()));
        let arm = root.join("Arm.vst3");
        binary(&arm, 0xaa64);
        assert_eq!(check_binary_for(&arm, Target::Windows), Err(ARM.into()));
        let text = root.join("Text.vst3");
        std::fs::write(&text, "hello").unwrap();
        assert_eq!(check_binary_for(&text, Target::Windows), Err(NOT_VST3.into()));
    }

    #[test]
    fn mac_bundles_locate_by_their_info_plist() {
        let root = dir("mac");
        // The executable's name differs from the bundle's: Info.plist says which.
        let bundle = root.join("Khot Gain.vst3");
        let inside = bundle.join("Contents").join("MacOS").join("KhotGain");
        mach_o(&inside, &[CPU_X86_64, CPU_ARM64]);
        plist(&bundle, "KhotGain");
        let expected = Located { bundle: bundle.clone(), binary: inside.clone() };
        assert_eq!(locate_for(&bundle, Target::MacArm), Ok(expected.clone()));
        assert_eq!(locate_for(&inside, Target::MacArm), Ok(expected));
        assert_eq!(check_binary_for(&inside, Target::MacArm), Ok(()));
        assert_eq!(check_binary_for(&inside, Target::MacIntel), Ok(()));

        // No Info.plist: the file named like the bundle.
        let plain = root.join("Plain.vst3");
        let plain_binary = plain.join("Contents").join("MacOS").join("Plain");
        mach_o(&plain_binary, &[CPU_ARM64]);
        std::fs::write(plain.join("Contents").join("MacOS").join("notes.txt"), "x").unwrap();
        assert_eq!(locate_for(&plain, Target::MacArm), Ok(Located { bundle: plain.clone(), binary: plain_binary }));
        assert_eq!(executable_in_plist("<key>CFBundleExecutable</key><string>A &amp; B</string>"), Some("A & B".into()));
        assert_eq!(executable_in_plist("<key>CFBundleExecutable</key><key>Other</key><string>B</string>"), None);
    }

    #[test]
    fn each_platform_names_the_other_ones_plugins() {
        let root = dir("cross");
        let windows = root.join("Win.vst3");
        let dll = windows.join("Contents").join("x86_64-win").join("Win.vst3");
        binary(&dll, 0x8664);
        assert_eq!(locate_for(&windows, Target::MacArm), Err(WINDOWS_ONLY.into()));
        assert_eq!(locate_for(&dll, Target::MacArm), Err(WINDOWS_ONLY.into()));
        assert_eq!(check_binary_for(&dll, Target::MacIntel), Err(WINDOWS_ONLY.into()));

        let mac = root.join("Mac.vst3");
        let inside = mac.join("Contents").join("MacOS").join("Mac");
        mach_o(&inside, &[CPU_ARM64]);
        assert_eq!(locate_for(&mac, Target::Windows), Err(MAC_ONLY.into()));
        assert_eq!(locate_for(&inside, Target::Windows), Err(MAC_ONLY.into()));
        assert_eq!(check_binary_for(&inside, Target::Windows), Err(MAC_ONLY.into()));

        // A bundle with both is each platform's own.
        binary(&mac.join("Contents").join("x86_64-win").join("Mac.vst3"), 0x8664);
        assert!(locate_for(&mac, Target::Windows).is_ok());
        assert!(locate_for(&mac, Target::MacArm).is_ok());
    }

    #[test]
    fn mac_binaries_must_have_code_for_this_processor() {
        let root = dir("arch");
        let intel = root.join("intel");
        mach_o(&intel, &[CPU_X86_64]);
        assert_eq!(check_binary_for(&intel, Target::MacArm), Err(INTEL_ONLY.into()));
        assert_eq!(check_binary_for(&intel, Target::MacIntel), Ok(()));
        let arm = root.join("arm");
        mach_o(&arm, &[CPU_ARM64]);
        assert_eq!(check_binary_for(&arm, Target::MacIntel), Err(APPLE_SILICON_ONLY.into()));
        let old = root.join("old");
        mach_o(&old, &[CPU_X86, 18]);
        assert_eq!(check_binary_for(&old, Target::MacIntel), Err(NOT_64_BIT.into()));
        let class = root.join("class");
        std::fs::write(&class, [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52]).unwrap();
        assert_eq!(check_binary_for(&class, Target::MacArm), Err(NOT_VST3.into()));
    }
}
