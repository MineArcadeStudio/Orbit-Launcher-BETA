//! Which of an instance's folders a file belongs in, told from what's inside it.

use std::path::Path;

/// "mods", "resourcepacks", "shaderpacks" or "datapacks"; None when it's none of these or can't be told.
pub fn folder_for(file: &Path) -> Option<&'static str> {
    if file.extension()?.eq_ignore_ascii_case("jar") {
        return Some("mods");
    }
    let archive = zip::ZipArchive::new(std::fs::File::open(file).ok()?).ok()?;
    let names: Vec<String> = archive.file_names().filter_map(|n| Some(n.ok()?.replace('\\', "/"))).filter(|n| !n.starts_with("__MACOSX/")).collect();
    // A pack zipped together with the folder it was in: look inside that folder.
    let top = names.first()?.split_once('/').map(|(t, _)| format!("{t}/"));
    let is_part = |t: &str| ["assets/", "data/", "shaders/", "META-INF/"].contains(&t);
    match top.filter(|t| !is_part(t) && names.iter().all(|n| n.starts_with(t.as_str()))) {
        Some(t) => folder_of(names.iter().map(|n| &n[t.len()..])),
        None => folder_of(names.iter().map(String::as_str)),
    }
}

fn folder_of<'a>(names: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    let (mut code, mut shader, mut mcmeta, mut assets, mut data) = (false, false, false, 0, 0);
    for n in names.filter(|n| !n.is_empty() && !n.ends_with('/')) {
        match n {
            // a whole modpack or a world: neither goes in one of these folders
            "modrinth.index.json" | "manifest.json" | "level.dat" => return None,
            "fabric.mod.json" | "quilt.mod.json" | "mcmod.info" | "litemod.json" | "META-INF/mods.toml" | "META-INF/neoforge.mods.toml" => code = true,
            "pack.mcmeta" => mcmeta = true,
            _ if n.ends_with(".class") => code = true,
            _ if n.starts_with("shaders/") => shader = true,
            _ if n.starts_with("assets/") => assets += 1,
            _ if n.starts_with("data/") => data += 1,
            _ => {}
        }
    }
    if code {
        // old Forge mods come as .zip
        Some("mods")
    } else if shader {
        Some("shaderpacks")
    } else if mcmeta && data > assets {
        Some("datapacks")
    } else if mcmeta || assets > 0 {
        Some("resourcepacks")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn files_go_where_they_belong() {
        let dir = std::env::temp_dir().join(format!("orbit-launcher-kind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |file: &str, inside: &[&str], want: Option<&str>| {
            let path = dir.join(file);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for name in inside {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(b"x").unwrap();
            }
            zip.finish().unwrap();
            assert_eq!(folder_for(&path), want, "{file}: {inside:?}");
        };
        check("sodium.JAR", &["fabric.mod.json"], Some("mods"));
        check("old-forge.zip", &["mcmod.info", "assets/mod/a.png"], Some("mods"));
        check("older-forge.zip", &["net/thing/Mod.class"], Some("mods"));
        check("faithful.zip", &["pack.mcmeta", "assets/minecraft/textures/a.png"], Some("resourcepacks"));
        check("core-shaders.zip", &["pack.mcmeta", "assets/minecraft/shaders/core/a.fsh"], Some("resourcepacks"));
        check("bliss.zip", &["shaders/final.fsh", "LICENSE"], Some("shaderpacks"));
        check("zipped-folder.zip", &["Bliss/shaders/final.fsh", "Bliss/README.md"], Some("shaderpacks"));
        check("only-shaders.zip", &["shaders/final.fsh", "shaders/final.vsh"], Some("shaderpacks"));
        check("terralith.zip", &["pack.mcmeta", "data/terralith/a.json", "data/terralith/b.json", "assets/terralith/lang/en_us.json"], Some("datapacks"));
        check("zipped-pack.zip", &["Pack/pack.mcmeta", "Pack/assets/minecraft/a.png"], Some("resourcepacks"));
        check("modpack.zip", &["manifest.json", "overrides/config/a.toml"], None);
        check("world.zip", &["My World/level.dat", "My World/data/raids.dat"], None);
        check("notes.zip", &["notes.txt"], None);
        std::fs::write(dir.join("broken.zip"), "not a zip").unwrap();
        assert_eq!(folder_for(&dir.join("broken.zip")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ORBIT_KIND_DIR=<a game folder> : every file there should be sorted back to where it is.
    #[test]
    #[ignore]
    fn a_real_instance_sorts_the_same() {
        let root = std::path::PathBuf::from(std::env::var("ORBIT_KIND_DIR").unwrap());
        for folder in ["mods", "resourcepacks", "shaderpacks", "datapacks"] {
            let (mut right, mut wrong) = (0, Vec::new());
            for file in std::fs::read_dir(root.join(folder)).into_iter().flatten().flatten().map(|e| e.path()) {
                if !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip")) {
                    continue;
                }
                match folder_for(&file) {
                    Some(f) if f == folder => right += 1,
                    other => wrong.push(format!("{} -> {other:?}", file.file_name().unwrap().to_string_lossy())),
                }
            }
            println!("{folder}: {right} right, {} not {wrong:?}", wrong.len());
        }
    }
}
