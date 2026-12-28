#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// A game installation detected automatically from known PC launchers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedGame {
    pub display_name: String,
    pub exe_name: String,
    pub launcher: &'static str,
}

/// Scans well-known PC game launchers (Steam, Epic, Xbox/Game Pass, Battle.net, Riot, GOG, Ubisoft, EA)
/// using read-only manifest & registry lookups. Runs fast (<100ms typical) with zero external processes.
pub fn scan_installed_games() -> Vec<DetectedGame> {
    let mut results = Vec::new();
    let mut seen_exes = HashSet::new();

    let mut push_unique = |game: DetectedGame| {
        let exe_clean = game.exe_name.trim().to_string();
        let name_clean = game.display_name.trim().to_string();
        if exe_clean.is_empty()
            || name_clean.is_empty()
            || !exe_clean.to_ascii_lowercase().ends_with(".exe")
        {
            return;
        }
        let key = exe_clean.to_ascii_lowercase();
        if is_ignored_exe_name(&key) {
            return;
        }
        if seen_exes.insert(key) {
            results.push(DetectedGame {
                display_name: name_clean,
                exe_name: exe_clean,
                launcher: game.launcher,
            });
        }
    };

    for g in scan_steam_games() {
        push_unique(g);
    }
    for g in scan_epic_games() {
        push_unique(g);
    }
    for g in scan_xbox_games() {
        push_unique(g);
    }
    #[cfg(windows)]
    {
        for g in win_reg_scan::scan_registry_launchers() {
            push_unique(g);
        }
    }

    results.sort_by(|a, b| {
        a.display_name
            .to_ascii_lowercase()
            .cmp(&b.display_name.to_ascii_lowercase())
    });
    results
}

// ── Steam Scanner ─────────────────────────────────────────────────────────────

fn scan_steam_games() -> Vec<DetectedGame> {
    let mut out = Vec::new();
    let Some(steam_root) = detect_steam_root() else {
        return out;
    };

    let mut libraries = vec![steam_root.clone()];
    let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(content) = fs::read_to_string(&vdf_path) {
        for lib in parse_steam_library_folders(&content) {
            let pb = PathBuf::from(lib);
            let pb_lower = pb.to_string_lossy().to_ascii_lowercase();
            if !libraries
                .iter()
                .any(|existing| existing.to_string_lossy().to_ascii_lowercase() == pb_lower)
            {
                libraries.push(pb);
            }
        }
    }

    for lib in libraries {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                continue;
            }
            let Ok(acf) = fs::read_to_string(&path) else {
                continue;
            };
            let Some((name, install_dir)) = parse_steam_acf(&acf) else {
                continue;
            };
            if is_steam_runtime_or_tool(&name) {
                continue;
            }
            let game_dir = steamapps.join("common").join(&install_dir);
            if let Some(exe_name) = find_best_exe_in_dir(&game_dir, &name) {
                out.push(DetectedGame {
                    display_name: name,
                    exe_name,
                    launcher: "Steam",
                });
            }
        }
    }

    out
}

fn detect_steam_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = win_reg_scan::read_steam_path() {
            let pb = PathBuf::from(p);
            if pb.exists() {
                return Some(pb);
            }
        }
    }
    for fallback in [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
    ] {
        let pb = PathBuf::from(fallback);
        if pb.join("steamapps").exists() {
            return Some(pb);
        }
    }
    None
}

fn is_steam_runtime_or_tool(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("steamworks common redistributables")
        || l.starts_with("proton ")
        || l.starts_with("steam linux runtime")
        || l == "steamvr"
}

/// Parses `"path" "D:\\SteamLibrary"` entries out of Steam's `libraryfolders.vdf`.
pub(crate) fn parse_steam_library_folders(vdf: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in vdf.lines() {
        if let Some((k, v)) = parse_vdf_kv_line(line) {
            if k.eq_ignore_ascii_case("path") && !v.is_empty() {
                paths.push(v.replace("\\\\", "\\"));
            }
        }
    }
    paths
}

/// Parses `"name"` and `"installdir"` from a Steam `appmanifest_*.acf` file.
pub(crate) fn parse_steam_acf(acf: &str) -> Option<(String, String)> {
    let mut name = None;
    let mut install_dir = None;
    for line in acf.lines() {
        if let Some((k, v)) = parse_vdf_kv_line(line) {
            if k.eq_ignore_ascii_case("name") && name.is_none() {
                name = Some(v);
            } else if k.eq_ignore_ascii_case("installdir") && install_dir.is_none() {
                install_dir = Some(v);
            }
        }
    }
    match (name, install_dir) {
        (Some(n), Some(d)) if !n.is_empty() && !d.is_empty() => Some((n, d)),
        _ => None,
    }
}

fn parse_vdf_kv_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('"') {
        return None;
    }
    let mut quotes = Vec::with_capacity(4);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            quotes.push(i);
            if quotes.len() == 4 {
                break;
            }
        }
        i += 1;
    }
    if quotes.len() < 4 {
        return None;
    }
    let key = trimmed[quotes[0] + 1..quotes[1]].to_string();
    let val = trimmed[quotes[2] + 1..quotes[3]].to_string();
    Some((key, val))
}

// ── Epic Games Scanner ────────────────────────────────────────────────────────

fn scan_epic_games() -> Vec<DetectedGame> {
    let mut out = Vec::new();
    let manifest_dir = PathBuf::from(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests");
    let Ok(entries) = fs::read_dir(&manifest_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("item") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(game) = parse_epic_manifest(&raw) {
            out.push(game);
        }
    }
    out
}

pub(crate) fn parse_epic_manifest(raw: &str) -> Option<DetectedGame> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    if val
        .get("bIsIncompleteInstall")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let display_name = val.get("DisplayName")?.as_str()?.trim().to_string();
    if display_name.is_empty() {
        return None;
    }
    let install_loc = val
        .get("InstallLocation")
        .and_then(|v| v.as_str())
        .map(PathBuf::from);
    let launch_exe = val
        .get("LaunchExecutable")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    // Prefer LaunchExecutable if it's a real game exe; if it's a launcher/empty, inspect install dir
    let mut exe_name = extract_exe_filename(launch_exe);
    if let Some(ref dir) = install_loc {
        if exe_name
            .as_deref()
            .map(|e| is_ignored_exe_name(&e.to_ascii_lowercase()))
            .unwrap_or(true)
        {
            if let Some(best) = find_best_exe_in_dir(dir, &display_name) {
                exe_name = Some(best);
            }
        }
    }

    Some(DetectedGame {
        display_name,
        exe_name: exe_name?,
        launcher: "Epic Games",
    })
}

// ── Xbox / PC Game Pass Scanner ───────────────────────────────────────────────

fn fixed_drive_letters() -> Vec<char> {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        const DRIVE_FIXED: u32 = 3;
        let mask = unsafe { GetLogicalDrives() };
        let mut out = Vec::new();
        for i in 2u32..26u32 {
            if (mask & (1 << i)) == 0 {
                continue;
            }
            let ch = (b'A' + i as u8) as char;
            let root = HSTRING::from(format!("{ch}:\\"));
            let ty = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
            if ty == DRIVE_FIXED {
                out.push(ch);
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        vec!['C']
    }
}

fn scan_xbox_games() -> Vec<DetectedGame> {
    let mut out = Vec::new();
    for drive in fixed_drive_letters() {
        let xbox_root = PathBuf::from(format!("{drive}:\\XboxGames"));
        if !xbox_root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&xbox_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let game_root = entry.path();
            if !game_root.is_dir() {
                continue;
            }
            let folder_name = game_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let content_dir = if game_root.join("Content").is_dir() {
                game_root.join("Content")
            } else {
                game_root.clone()
            };

            let config_path = content_dir.join("MicrosoftGame.config");
            let parsed = fs::read_to_string(&config_path)
                .ok()
                .and_then(|xml| parse_xbox_game_config(&xml, &folder_name));

            if let Some((name, exe_opt)) = parsed {
                let exe = exe_opt.or_else(|| find_best_exe_in_dir(&content_dir, &name));
                if let Some(exe_name) = exe {
                    out.push(DetectedGame {
                        display_name: name,
                        exe_name,
                        launcher: "Xbox",
                    });
                }
            } else if !folder_name.is_empty() {
                if let Some(exe_name) = find_best_exe_in_dir(&content_dir, &folder_name) {
                    out.push(DetectedGame {
                        display_name: folder_name,
                        exe_name,
                        launcher: "Xbox",
                    });
                }
            }
        }
    }
    out
}

/// Parses `DefaultDisplayName` and `<Executable Name="..."/>` from Xbox `MicrosoftGame.config`.
pub(crate) fn parse_xbox_game_config(
    xml: &str,
    fallback_name: &str,
) -> Option<(String, Option<String>)> {
    let raw_name = extract_xml_attr(xml, "DefaultDisplayName")
        .or_else(|| extract_xml_attr(xml, "DisplayName"))
        .unwrap_or_else(|| fallback_name.to_string());
    let display_name = if raw_name.trim().is_empty() || raw_name.starts_with("ms-resource:") {
        fallback_name.to_string()
    } else {
        raw_name
    };
    if display_name.trim().is_empty() {
        return None;
    }

    // Find `<Executable ... Name="foo.exe"` (skipping `<ExecutableList>`)
    let mut exe_name = None;
    let xml_lower = xml.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = xml_lower[search_from..].find("<executable") {
        let pos = search_from + rel;
        let next_ch = xml_lower.as_bytes().get(pos + "<executable".len()).copied();
        if matches!(next_ch, Some(b' ' | b'\t' | b'\r' | b'\n')) {
            let slice = &xml[pos..];
            let end = slice.find('>').unwrap_or(slice.len());
            let tag = &slice[..end];
            if let Some(val) = extract_xml_attr(tag, "Name") {
                exe_name = extract_exe_filename(&val);
                if exe_name.is_some() {
                    break;
                }
            }
        }
        search_from = pos + "<executable".len();
    }

    Some((display_name, exe_name))
}

fn find_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().find(needle_lower)
}

fn extract_xml_attr(text: &str, attr_name: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pattern = format!("{}=\"", attr_name.to_ascii_lowercase());
    let idx = lower.find(&pattern)?;
    let start = idx + pattern.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

// ── Smart `.exe` Scoring & Helpers ────────────────────────────────────────────

pub(crate) fn extract_exe_filename(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    let fname = cleaned.rsplit(['\\', '/']).next()?.trim();
    if fname.to_ascii_lowercase().ends_with(".exe") && fname.len() > 4 {
        Some(fname.to_string())
    } else {
        None
    }
}

fn is_ignored_exe_name(lower_exe: &str) -> bool {
    const BLOCKED_SUBSTRINGS: &[&str] = &[
        "unins",
        "uninstall",
        "crash",
        "vc_redist",
        "vcredist",
        "dxsetup",
        "directx",
        "ue4prereq",
        "ueprereq",
        "easyanticheat",
        "eac_",
        "battleye",
        "beservice",
        "belauncher",
        "redist",
        "dotnet",
        "physx",
        "unitycrashhandler",
        "cefprocess",
        "webhelper",
        "subprocess",
        "bugreport",
        "reporter",
        "cleanup",
        "activationui",
        "touchup",
        "installer",
        "updater",
        "patcher",
        "createdump",
        "register",
        "elevation",
        "helper",
        "service",
        "watchdog",
        "telemetry",
    ];
    BLOCKED_SUBSTRINGS.iter().any(|b| lower_exe.contains(b))
}

/// Walks up to depth 3 inside `root` (bounded to avoid stalling) and picks the most likely game `.exe`.
pub(crate) fn find_best_exe_in_dir(root: &Path, display_name: &str) -> Option<String> {
    if !root.is_dir() {
        return None;
    }

    let name_tokens: Vec<String> = display_name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 3)
        .map(ToString::to_string)
        .collect();

    let mut best: Option<(i32, u64, String)> = None;
    let mut visited = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0u8)];

    while let Some((dir, depth)) = stack.pop() {
        if visited >= 400 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= 400 {
                break;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < 3 {
                    let dname = entry
                        .file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase();
                    if !matches!(
                        dname.as_str(),
                        "_commonredist"
                            | "redist"
                            | "directx"
                            | "support"
                            | "easyanticheat"
                            | "battleye"
                            | "logs"
                            | "saved"
                            | "content"
                            | "assets"
                            | "movies"
                            | "shaders"
                    ) {
                        stack.push((path, depth + 1));
                    }
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            let lower = fname.to_ascii_lowercase();
            if !lower.ends_with(".exe") || is_ignored_exe_name(&lower) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let score = score_exe_candidate(&lower, &name_tokens, depth, size);

            let replace = match &best {
                None => true,
                Some((b_score, b_size, _)) => score > *b_score || (score == *b_score && size > *b_size),
            };
            if replace {
                best = Some((score, size, fname));
            }
        }
    }

    best.map(|(_, _, fname)| fname)
}

fn score_exe_candidate(lower_exe: &str, name_tokens: &[String], depth: u8, size: u64) -> i32 {
    let mut score = 0i32;
    let stem = lower_exe.strip_suffix(".exe").unwrap_or(lower_exe);

    // Unreal Engine actual shipping binary (e.g. Game-Win64-Shipping.exe)
    if stem.ends_with("-win64-shipping") || stem.ends_with("_win64_shipping") {
        score += 45;
    }

    // Name token overlap
    let mut matched_tokens = 0;
    for tok in name_tokens {
        if stem.contains(tok.as_str()) {
            matched_tokens += 1;
        }
    }
    if matched_tokens > 0 {
        score += 30 + (matched_tokens * 8).min(24);
    }

    // Penalize generic launchers / tools / servers
    for penalty in ["launcher", "setup", "config", "server", "editor", "benchmark", "tool"] {
        if stem.contains(penalty) {
            score -= 25;
        }
    }

    // Larger binaries are far more likely to be the actual game engine executable
    if size >= 25 * 1024 * 1024 {
        score += 22;
    } else if size >= 5 * 1024 * 1024 {
        score += 12;
    } else if size < 400 * 1024 {
        score -= 12;
    }

    if depth <= 1 {
        score += 5;
    }

    score
}

// ── Windows Registry Launchers (Steam path, Battle.net, Riot, GOG, Ubisoft, EA) ─

#[cfg(windows)]
mod win_reg_scan {
    use super::{extract_exe_filename, find_best_exe_in_dir, DetectedGame};
    use std::path::PathBuf;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    pub fn read_steam_path() -> Option<String> {
        read_reg_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
            .or_else(|| {
                read_reg_string(
                    HKEY_LOCAL_MACHINE,
                    r"SOFTWARE\WOW6432Node\Valve\Steam",
                    "InstallPath",
                )
            })
            .map(|s| s.replace('/', "\\"))
    }

    pub fn scan_registry_launchers() -> Vec<DetectedGame> {
        let mut out = Vec::new();
        scan_uninstall_launchers(&mut out);
        scan_gog_games(&mut out);
        scan_ubisoft_games(&mut out);
        out
    }

    fn scan_uninstall_launchers(out: &mut Vec<DetectedGame>) {
        let roots = [
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        for (root, base_path) in roots {
            for sub in enum_subkeys(root, base_path) {
                let full_key = format!(r"{base_path}\{sub}");
                let Some(hkey) = open_reg_key(root, &full_key) else {
                    continue;
                };
                let display_name = read_reg_value_open(hkey, "DisplayName");
                let publisher = read_reg_value_open(hkey, "Publisher").unwrap_or_default();
                let install_loc = read_reg_value_open(hkey, "InstallLocation");
                let display_icon = read_reg_value_open(hkey, "DisplayIcon");
                unsafe {
                    let _ = RegCloseKey(hkey);
                }

                let Some(display_name) = display_name else {
                    continue;
                };

                let pub_lower = publisher.to_ascii_lowercase();
                let name_lower = display_name.to_ascii_lowercase();
                let sub_lower = sub.to_ascii_lowercase();

                let launcher = if pub_lower.contains("blizzard") {
                    if name_lower == "battle.net" || name_lower.contains("battle.net") {
                        continue;
                    }
                    Some("Battle.net")
                } else if sub_lower.starts_with("riot game ") || pub_lower.contains("riot games") {
                    if name_lower.contains("riot client") || name_lower.contains("vanguard") {
                        continue;
                    }
                    Some("Riot Games")
                } else if pub_lower.contains("electronic arts")
                    || install_loc
                        .as_deref()
                        .map(|p| p.to_ascii_lowercase().contains("ea games"))
                        .unwrap_or(false)
                {
                    if name_lower == "ea app" || name_lower == "origin" || name_lower.contains("anticheat") {
                        continue;
                    }
                    Some("EA App")
                } else {
                    None
                };

                let Some(launcher) = launcher else {
                    continue;
                };

                let mut exe = install_loc
                    .as_deref()
                    .and_then(|dir| find_best_exe_in_dir(&PathBuf::from(dir), &display_name));
                if exe.is_none() {
                    exe = display_icon.as_deref().and_then(extract_exe_filename);
                }
                if let Some(exe_name) = exe {
                    out.push(DetectedGame {
                        display_name,
                        exe_name,
                        launcher,
                    });
                }
            }
        }
    }

    fn scan_gog_games(out: &mut Vec<DetectedGame>) {
        let base = r"SOFTWARE\WOW6432Node\GOG.com\Games";
        for sub in enum_subkeys(HKEY_LOCAL_MACHINE, base) {
            let full = format!(r"{base}\{sub}");
            let Some(name) = read_reg_string(HKEY_LOCAL_MACHINE, &full, "gameName") else {
                continue;
            };
            let exe = read_reg_string(HKEY_LOCAL_MACHINE, &full, "exe")
                .as_deref()
                .and_then(extract_exe_filename)
                .or_else(|| {
                    read_reg_string(HKEY_LOCAL_MACHINE, &full, "path")
                        .and_then(|p| find_best_exe_in_dir(&PathBuf::from(p), &name))
                });
            if let Some(exe_name) = exe {
                out.push(DetectedGame {
                    display_name: name,
                    exe_name,
                    launcher: "GOG",
                });
            }
        }
    }

    fn scan_ubisoft_games(out: &mut Vec<DetectedGame>) {
        let base = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
        for sub in enum_subkeys(HKEY_LOCAL_MACHINE, base) {
            let full = format!(r"{base}\{sub}");
            let Some(dir_str) = read_reg_string(HKEY_LOCAL_MACHINE, &full, "InstallDir") else {
                continue;
            };
            let dir = PathBuf::from(dir_str.trim_end_matches(['\\', '/']));
            let Some(name) = dir.file_name().and_then(|s| s.to_str()).map(ToString::to_string) else {
                continue;
            };
            if let Some(exe_name) = find_best_exe_in_dir(&dir, &name) {
                out.push(DetectedGame {
                    display_name: name,
                    exe_name,
                    launcher: "Ubisoft",
                });
            }
        }
    }

    fn enum_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
        let mut names = Vec::new();
        let subkey_h = HSTRING::from(subkey);
        let mut hkey = HKEY::default();
        unsafe {
            if RegOpenKeyExW(root, PCWSTR(subkey_h.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
                return names;
            }
            let mut idx = 0u32;
            let mut buf = [0u16; 256];
            loop {
                let mut len = buf.len() as u32;
                let res = RegEnumKeyExW(
                    hkey,
                    idx,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                );
                if res.is_err() {
                    break;
                }
                names.push(String::from_utf16_lossy(&buf[..len as usize]));
                idx += 1;
            }
            let _ = RegCloseKey(hkey);
        }
        names
    }

    fn open_reg_key(root: HKEY, subkey: &str) -> Option<HKEY> {
        let subkey_h = HSTRING::from(subkey);
        let mut hkey = HKEY::default();
        unsafe {
            if RegOpenKeyExW(root, PCWSTR(subkey_h.as_ptr()), 0, KEY_READ, &mut hkey).is_ok() {
                Some(hkey)
            } else {
                None
            }
        }
    }

    fn read_reg_value_open(hkey: HKEY, value_name: &str) -> Option<String> {
        let val_h = HSTRING::from(value_name);
        unsafe {
            let mut val_type = REG_VALUE_TYPE(0);
            let mut buf = [0u8; 1024];
            let mut len = buf.len() as u32;
            let ok = RegQueryValueExW(
                hkey,
                PCWSTR(val_h.as_ptr()),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
            .is_ok();
            if !ok || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || len < 2 {
                return None;
            }
            let u16_len = (len as usize) / 2;
            let mut wide = Vec::with_capacity(u16_len);
            for chunk in buf[..u16_len * 2].chunks_exact(2) {
                wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            while wide.last() == Some(&0) {
                wide.pop();
            }
            let s = String::from_utf16_lossy(&wide).trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
    }

    fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let hkey = open_reg_key(root, subkey)?;
        let val = read_reg_value_open(hkey, value_name);
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        val
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_vdf_and_acf() {
        let vdf = r#"
        "libraryfolders"
        {
            "0"
            {
                "path"		"C:\\Program Files (x86)\\Steam"
            }
            "1"
            {
                "path"		"D:\\SteamLibrary"
            }
        }
        "#;
        let libs = parse_steam_library_folders(vdf);
        assert_eq!(libs, vec![r"C:\Program Files (x86)\Steam", r"D:\SteamLibrary"]);

        let acf = r#"
        "AppState"
        {
            "appid"		"1091500"
            "name"		"Cyberpunk 2077"
            "installdir"		"Cyberpunk 2077"
        }
        "#;
        assert_eq!(
            parse_steam_acf(acf),
            Some(("Cyberpunk 2077".into(), "Cyberpunk 2077".into()))
        );
    }

    #[test]
    fn parses_epic_manifest_json() {
        let json = r#"{
            "DisplayName": "Alan Wake 2",
            "InstallLocation": "Z:\\NonExistent\\AlanWake2",
            "LaunchExecutable": "AlanWake2.exe",
            "bIsIncompleteInstall": false
        }"#;
        let g = parse_epic_manifest(json).expect("epic game");
        assert_eq!(g.display_name, "Alan Wake 2");
        assert_eq!(g.exe_name, "AlanWake2.exe");
        assert_eq!(g.launcher, "Epic Games");
    }

    #[test]
    fn parses_xbox_game_config_xml() {
        let xml = r#"<Game configVersion="1">
            <ExecutableList><Executable Name="ForzaHorizon5.exe" Id="Game"/></ExecutableList>
            <ShellVisuals DefaultDisplayName="Forza Horizon 5" />
        </Game>"#;
        assert_eq!(
            parse_xbox_game_config(xml, "Forza"),
            Some(("Forza Horizon 5".into(), Some("ForzaHorizon5.exe".into())))
        );
    }

    #[test]
    fn prefers_unreal_shipping_over_launcher() {
        let tokens = vec!["palworld".into()];
        let s_ship = score_exe_candidate("palworld-win64-shipping.exe", &tokens, 2, 80_000_000);
        let s_boot = score_exe_candidate("palworld-launcher.exe", &tokens, 0, 500_000);
        assert!(s_ship > s_boot);
    }
}
