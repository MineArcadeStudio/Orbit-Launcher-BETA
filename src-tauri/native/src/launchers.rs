//! Which other launchers are installed on this PC, with their own icons, for importing from them.
//! Windows keeps the list (what's in the Start menu, Store apps included) and draws the icons, so nothing
//! of theirs ships with Orbit. A few usual places are checked too, for one without a Start menu entry.

use orbit_launcher_lib::core::import::ImportSource;

use crate::ctx::Pixels;

pub struct Installed {
    pub kind: ImportSource,
    pub icon: Option<Pixels>,
}

/// The launcher this Start menu entry is, if it's one Orbit can import from.
fn known(name: &str) -> Option<ImportSource> {
    let name = name.trim().to_lowercase();
    match name.as_str() {
        "minecraft launcher" => Some(ImportSource::Minecraft),
        "modrinth app" => Some(ImportSource::Modrinth),
        "multimc" => Some(ImportSource::MultiMC),
        "curseforge" | "curseforge app" => Some(ImportSource::CurseForge),
        "prism launcher" | "prismlauncher" => Some(ImportSource::Prism),
        _ => None,
    }
}

/// In the order they're shown. Slow (Windows reads the whole Start menu): never on the window's thread.
pub fn installed() -> Vec<Installed> {
    #[cfg(windows)]
    {
        // Its own thread, so the COM setup never touches anyone else's.
        let mut found = std::thread::spawn(windows_list).join().unwrap_or_default();
        found.sort_by_key(|i| ImportSource::LAUNCHERS.iter().position(|k| *k == i.kind));
        found
    }
    // Elsewhere: whichever has its folder.
    #[cfg(not(windows))]
    ImportSource::LAUNCHERS.into_iter().filter(|k| k.has_data()).map(|kind| Installed { kind, icon: None }).collect()
}

#[cfg(windows)]
fn usual_places() -> Vec<(ImportSource, std::path::PathBuf)> {
    let at = |var: &str, rest: &str| std::env::var_os(var).map(|v| std::path::PathBuf::from(v).join(rest));
    [
        (ImportSource::Prism, at("LOCALAPPDATA", r"Programs\PrismLauncher\prismlauncher.exe")),
        (ImportSource::Prism, at("ProgramFiles", r"PrismLauncher\prismlauncher.exe")),
        (ImportSource::MultiMC, at("APPDATA", r"MultiMC\MultiMC.exe")),
        (ImportSource::CurseForge, at("LOCALAPPDATA", r"Programs\CurseForge Windows\CurseForge.exe")),
        (ImportSource::Modrinth, at("LOCALAPPDATA", r"Modrinth App\Modrinth App.exe")),
        (ImportSource::Minecraft, at("ProgramFiles(x86)", r"Minecraft Launcher\MinecraftLauncher.exe")),
        (ImportSource::Minecraft, at("SystemDrive", r"\XboxGames\Minecraft Launcher\Content\Minecraft.exe")),
    ]
    .into_iter()
    .filter_map(|(k, p)| p.filter(|p| p.is_file()).map(|p| (k, p)))
    .collect()
}

#[cfg(windows)]
fn windows_list() -> Vec<Installed> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHGetKnownFolderItem, KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY};

    let mut found: Vec<Installed> = Vec::new();
    let mut add = |kind: ImportSource, item: &IShellItem| {
        if !found.iter().any(|f| f.kind == kind) {
            found.push(Installed { kind, icon: icon(item) });
        }
    };
    // SAFETY: plain COM calls on this thread only. Everything they hand out is dropped or freed before COM closes.
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return found;
        }
        let list = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None).and_then(|apps| apps.BindToHandler::<_, IEnumShellItems>(None::<&IBindCtx>, &BHID_EnumItems));
        match list {
            Ok(list) => loop {
                let mut next = [None];
                let mut got = 0;
                if list.Next(&mut next, Some(&mut got)).is_err() || got == 0 {
                    break;
                }
                let Some(item) = next[0].take() else { break };
                let Ok(name) = item.GetDisplayName(SIGDN_NORMALDISPLAY) else { continue };
                let kind = name.to_string().ok().and_then(|n| known(&n));
                CoTaskMemFree(Some(name.0 as *const _));
                if let Some(kind) = kind {
                    add(kind, &item);
                }
            },
            Err(e) => log::warn!("launchers: couldn't read the Start menu: {e}"),
        }
        for (kind, exe) in usual_places() {
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(exe.as_os_str()), None::<&IBindCtx>) {
                add(kind, &item);
            }
        }
        CoUninitialize();
    }
    found
}

/// The icon Windows shows for it, about 96 pixels.
#[cfg(windows)]
fn icon(item: &windows::Win32::UI::Shell::IShellItem) -> Option<Pixels> {
    use windows::core::Interface;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SIIGBF_ICONONLY};

    // SAFETY: the bitmap is ours until DeleteObject; the buffer is exactly the size asked for.
    unsafe {
        let bitmap = item.cast::<IShellItemImageFactory>().ok()?.GetImage(SIZE { cx: 96, cy: 96 }, SIIGBF_ICONONLY).ok()?;
        let mut about = BITMAP::default();
        GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut about as *mut _ as *mut _));
        let (w, h) = (about.bmWidth, about.bmHeight.abs());
        let mut out = None;
        if (1..=512).contains(&w) && (1..=512).contains(&h) {
            let mut info = BITMAPINFO {
                // Negative height: top row first.
                bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut pixels = Pixels::new(w as u32, h as u32);
            let bytes = pixels.make_mut_bytes();
            let screen = GetDC(None);
            let lines = GetDIBits(screen, bitmap, 0, h as u32, Some(bytes.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, screen);
            if lines == h {
                // Blue first and premultiplied, to red first and plain.
                for p in bytes.chunks_exact_mut(4) {
                    let a = p[3].max(1) as u32;
                    let plain = |c: u8| (c as u32 * 255 / a).min(255) as u8;
                    (p[0], p[1], p[2]) = (plain(p[2]), plain(p[1]), plain(p[0]));
                }
                out = Some(pixels);
            }
        }
        let _ = DeleteObject(bitmap.into());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launchers_orbit_can_read() {
        assert_eq!(known("Prism Launcher"), Some(ImportSource::Prism));
        assert_eq!(known(" Minecraft Launcher "), Some(ImportSource::Minecraft));
        for other in ["Minecraft for Windows", "Uninstall Prism Launcher", "Lunar Client", "Modrinth", ""] {
            assert_eq!(known(other), None, "{other}");
        }
    }

    /// Whatever is installed here, each is listed once and its icon has something in it.
    #[test]
    fn this_pc() {
        let found = installed();
        for (i, f) in found.iter().enumerate() {
            println!("{:?}: icon {:?}", f.kind, f.icon.as_ref().map(|p| (p.width(), p.height())));
            assert!(!found[..i].iter().any(|g| g.kind == f.kind));
            if let Some(p) = &f.icon {
                assert!(p.as_bytes().chunks_exact(4).any(|c| c[3] > 0));
            }
        }
    }
}
