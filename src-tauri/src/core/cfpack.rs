//! CurseForge modpack (`.zip` with a `manifest.json`) support.
//!
//! CurseForge packs ship as a plain zip archive containing:
//! * `manifest.json` – Minecraft version, loader, and the CurseForge file ids
//!   of every mod in the pack
//! * `overrides/` (or a custom folder named by the manifest) – files copied
//!   verbatim into the game directory
//!
//! Unlike `.mrpack`, the format carries no URLs: each entry is a
//! `(projectID, fileID)` pair that has to be resolved through the API.
//!
//! See <https://support.curseforge.com/en/support/solutions/articles/29000059189>.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::download::{download_each, DownloadSpec, Progress, ProgressSink};
use super::instance::{content_dir, InstalledProject, LoaderKind, MissingFile};
use super::modpack::ModpackPreview;
use super::path_security::{
    destination_is_within, is_safe_archive_path, is_safe_filename,
};
use crate::api::curseforge::{self, CurseForgeClient};
use crate::api::modrinth::{ModrinthClient, Project, Version};
use crate::error::{LauncherError, Result};

/// Ids per batch resolution request, comfortably under the API's limits.
const BATCH: usize = 50;

/// The `manifest.json` at the root of a CurseForge pack.
#[derive(Debug, Clone, Deserialize)]
pub struct CfManifest {
    pub minecraft: CfManifestMinecraft,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub files: Vec<CfManifestFile>,
    /// Folder inside the archive whose contents land in the game directory.
    #[serde(rename = "overrides", default = "default_overrides")]
    pub overrides: String,
}

fn default_overrides() -> String {
    "overrides".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfManifestMinecraft {
    pub version: String,
    #[serde(default)]
    pub mod_loaders: Vec<CfModLoader>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CfModLoader {
    /// e.g. `fabric-0.16.9`, `forge-47.2.0`, `neoforge-21.1.172`.
    pub id: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CfManifestFile {
    #[serde(rename = "projectID")]
    pub project_id: i64,
    #[serde(rename = "fileID")]
    pub file_id: i64,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

impl CfManifest {
    /// Derive the loader + version triple from the `modLoaders` list.
    ///
    /// The primary entry wins; otherwise the first one. Entries that don't
    /// name a loader we can install (`minecraft`, legacy `rift`, …) fall back
    /// to vanilla rather than failing the whole pack.
    pub fn loader_info(&self) -> (LoaderKind, Option<String>) {
        let chosen = self
            .minecraft
            .mod_loaders
            .iter()
            .find(|l| l.primary)
            .or_else(|| self.minecraft.mod_loaders.first());

        let Some(loader) = chosen else {
            return (LoaderKind::Vanilla, None);
        };
        let (name, version) = loader.id.split_once('-').unwrap_or((&loader.id, ""));
        let kind = match name.to_ascii_lowercase().as_str() {
            "fabric" => LoaderKind::Fabric,
            "quilt" => LoaderKind::Quilt,
            "neoforge" => LoaderKind::NeoForge,
            "forge" => LoaderKind::Forge,
            // Vanilla has no loader version to speak of — a `minecraft-1.21.1`
            // style suffix would only pollute the instance record.
            _ => return (LoaderKind::Vanilla, None),
        };
        let version = (!version.is_empty()).then(|| version.to_string());
        (kind, version)
    }

    pub fn preview(&self) -> ModpackPreview {
        let (loader, loader_version) = self.loader_info();
        ModpackPreview {
            name: self.name.clone(),
            summary: None,
            version_id: self.version.clone(),
            game_version: self.minecraft.version.clone(),
            loader,
            loader_version,
            file_count: self.files.len(),
            // Sizes aren't in the manifest; the caller can leave this at 0.
            total_size: 0,
            dependencies: Default::default(),
        }
    }
}

/// Read `manifest.json` from a CurseForge pack zip without extracting anything.
pub fn read_manifest(pack: &Path) -> Result<CfManifest> {
    // The path comes straight from a file dialog, so it may have been moved,
    // renamed or handed to us as something that isn't a file at all.
    let file = std::fs::File::open(pack).map_err(|e| {
        LauncherError::msg(format!(
            "Couldn't open '{}': {e}",
            pack.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| pack.display().to_string())
        ))
    })?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut entry = archive.by_name("manifest.json").map_err(|_| {
        LauncherError::msg("This file isn't a CurseForge modpack (no manifest.json).")
    })?;
    let mut raw = String::new();
    entry.read_to_string(&mut raw)?;
    Ok(serde_json::from_str(&raw)?)
}

/// Copy the pack's override folder into the game directory.
///
/// `overrides_dir` is the manifest's `overrides` value (usually just
/// "overrides"). Entries that try to escape the archive root are skipped.
pub fn extract_overrides(pack: &Path, game_dir: &Path, overrides_dir: &str) -> Result<()> {
    let file = std::fs::File::open(pack).map_err(|e| {
        LauncherError::msg(format!(
            "Couldn't open the pack archive '{}': {e}",
            pack.display()
        ))
    })?;
    let mut archive = zip::ZipArchive::new(file)?;
    let prefix = format!("{}/", overrides_dir.trim_end_matches('/'));

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.to_string();
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        if relative.is_empty() || entry.is_dir() {
            continue;
        }
        if !is_safe_archive_path(relative) {
            continue;
        }
        let out_path = game_dir.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                LauncherError::msg(format!("Couldn't create {}: {e}", parent.display()))
            })?;
        }
        if !destination_is_within(game_dir, &out_path) {
            continue;
        }
        let mut out = std::fs::File::create(&out_path).map_err(|e| {
            LauncherError::msg(format!("Couldn't create {}: {e}", out_path.display()))
        })?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| LauncherError::msg(format!("Couldn't write {}: {e}", out_path.display())))?;
    }
    Ok(())
}

/// What installing a CurseForge pack did.
pub struct CfInstall {
    /// One tracking record per installed mod, plus a record for the pack itself.
    pub records: Vec<InstalledProject>,
    /// The pack's mods that couldn't be installed and were left out, one line
    /// each for the player (name and CurseForge page).
    pub skipped: Vec<String>,
    /// The left-out files the player can fetch from CurseForge's website.
    pub missing: Vec<MissingFile>,
}

/// Install a CurseForge pack into an existing (already created) instance game
/// directory: download its files, then apply the overrides folder.
pub async fn install(
    http: &reqwest::Client,
    modrinth_base: &str,
    manifest: &CfManifest,
    pack: &Path,
    game_dir: &Path,
    concurrency: usize,
    sink: ProgressSink,
) -> Result<CfInstall> {
    let mut done = fetch_files(http, modrinth_base, &manifest.files, game_dir, concurrency, sink.clone()).await?;

    // ---- extract overrides ------------------------------------------------
    sink(Progress::new("extract", "Applying modpack overrides…"));
    let pack = pack.to_path_buf();
    let dest = game_dir.to_path_buf();
    let overrides_dir = manifest.overrides.clone();
    tokio::task::spawn_blocking(move || extract_overrides(&pack, &dest, &overrides_dir))
        .await
        .map_err(|e| LauncherError::msg(format!("override extraction failed: {e}")))??;

    // The pack itself, so update checks and the content list know where the
    // instance came from. The caller replaces this with the API-backed record
    // when the pack has a real CurseForge project id.
    done.records.push(InstalledProject {
        project_id: String::new(),
        version_id: manifest.version.clone(),
        title: manifest.name.clone(),
        icon_url: None,
        project_type: "modpack".into(),
        files: vec![],
        installed_at: Some(chrono::Utc::now().to_rfc3339()),
    });
    Ok(done)
}

/// Where a Modrinth pack lists what it couldn't include (Modrinth only allows files that are on Modrinth,
/// so Better MC and others name the rest here, for the Missing Mods Checker mod to ask the player for).
const LEFT_OUT_LIST: &str = "config/missing_mods_checker.json";

/// One entry of [`LEFT_OUT_LIST`].
#[derive(Debug, Deserialize)]
struct LeftOut {
    #[serde(default)]
    pattern: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    destination: String,
}

/// The files the pack in `game_dir` left out and that aren't there yet. The list comes with the pack, so
/// only the CurseForge file ids are taken from it: where the files come from is up to CurseForge's API.
pub fn left_out(game_dir: &Path) -> Vec<CfManifestFile> {
    let list = game_dir.join(LEFT_OUT_LIST);
    if !std::fs::metadata(&list).is_ok_and(|m| m.is_file() && m.len() < 1_000_000) {
        return vec![];
    }
    let entries: Vec<LeftOut> = match std::fs::read(&list).map(|raw| serde_json::from_slice(&raw)) {
        Ok(Ok(entries)) => entries,
        _ => {
            log::warn!("couldn't read {}", list.display());
            return vec![];
        }
    };
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|e| {
            // Already there, on or off?
            let known = matches!(e.destination.as_str(), "mods" | "resourcepacks" | "shaderpacks" | "datapacks");
            let there = known && is_safe_filename(&e.pattern) && {
                let folder = game_dir.join(&e.destination);
                folder.join(&e.pattern).exists() || folder.join(format!("{}.disabled", e.pattern)).exists()
            };
            !there
        })
        .filter_map(|e| curseforge::file_id_in(&e.url))
        .filter(|id| seen.insert(*id))
        .map(|file_id| CfManifestFile { project_id: 0, file_id, required: true })
        .collect()
}

/// Download files by their CurseForge ids into the right folders of `game_dir`.
///
/// Authors can stop CurseForge from handing their files to other launchers. Many of them publish the very
/// same file on Modrinth, so those come from there. What neither gives us (or what fails to download twice)
/// is left out and listed in [`CfInstall::skipped`], so the rest of the pack still installs, and in
/// [`CfInstall::missing`] when the player can fetch it from CurseForge's website.
pub async fn fetch_files(
    http: &reqwest::Client,
    modrinth_base: &str,
    files: &[CfManifestFile],
    game_dir: &Path,
    concurrency: usize,
    sink: ProgressSink,
) -> Result<CfInstall> {
    let client = CurseForgeClient::new(http.clone());

    // ---- resolve every manifest file id -----------------------------------
    sink(Progress::new("modpack", "Resolving pack files…"));
    let file_ids: Vec<i64> = files.iter().map(|f| f.file_id).collect();
    let mut versions: Vec<Version> = vec![];
    for chunk in file_ids.chunks(BATCH) {
        versions.extend(lookup(&client, chunk).await?);
    }

    let on_modrinth = fill_from_modrinth(&ModrinthClient::new(http.clone(), modrinth_base), &mut versions).await;

    // Files published without an inline URL fall back to the download-url
    // endpoint, one lookup at a time (rare enough not to batch).
    for version in &mut versions {
        if version
            .files
            .first()
            .map(|f| f.url.is_empty())
            .unwrap_or(true)
        {
            let Some(mod_id) = curseforge::modrinth_id_to_cf(&version.project_id) else {
                continue;
            };
            let file_id = version.id.rsplit(':').next().and_then(|f| f.parse().ok());
            let Some(file_id) = file_id else { continue };
            if let Ok(url) = client.download_url(mod_id, file_id).await {
                if let Some(file) = version.files.first_mut() {
                    file.url = url;
                }
            }
        }
    }

    // ---- titles and icons (cosmetic; failure degrades to file names) ------
    let mut mod_ids: Vec<i64> = versions
        .iter()
        .filter_map(|v| curseforge::modrinth_id_to_cf(&v.project_id))
        .collect();
    mod_ids.sort_unstable();
    mod_ids.dedup();
    let mut projects: HashMap<String, Project> = HashMap::new();
    for chunk in mod_ids.chunks(BATCH) {
        if let Ok(batch) = client.mods_batch(chunk).await {
            for project in batch {
                projects.insert(project.id.clone(), project);
            }
        }
    }

    // ---- leave out what can't be downloaded --------------------------------
    // Files CurseForge didn't return, or returned without a usable download
    // (authors can disable third-party downloads), are skipped and named so the
    // player knows what's missing; the rest of the pack still installs.
    let unavailable = missing_files(files, &versions);
    let mut skipped: Vec<String> = unavailable.iter().map(skipped_line).collect();
    let mut missing: Vec<MissingFile> = unavailable
        .iter()
        .filter_map(|f| versions.iter().find(|v| file_id(v) == Some(f.file_id)))
        .filter_map(|v| fetch_by_hand(v, projects.get(&v.project_id)))
        .collect();
    for line in &skipped {
        log::warn!("Skipping CurseForge pack file that can't be downloaded: {line}");
    }

    // ---- download the mods ------------------------------------------------
    let mut specs = vec![];
    let mut records: Vec<InstalledProject> = vec![];

    for version in &versions {
        let Some(file) = version.files.first() else {
            continue;
        };
        if file.url.is_empty() || !is_safe_filename(&file.filename) {
            // Required files that get here are already in `skipped`.
            log::warn!("Skipping CurseForge file {:?}", file.filename);
            continue;
        }
        let project = projects.get(&version.project_id);
        let project_type = project
            .map(|p| p.project_type.clone())
            .unwrap_or_else(|| "mod".into());

        // Resource packs and shaders ship in packs too; each goes to its own
        // folder rather than `mods/`.
        let folder = content_dir(game_dir, &project_type);
        std::fs::create_dir_all(&folder)?;
        if !destination_is_within(game_dir, &folder.join(&file.filename)) {
            return Err(LauncherError::msg(
                "The content folder resolves outside this instance.",
            ));
        }

        let filename = file.filename.clone();
        let mut spec = DownloadSpec::new(&file.url, folder.join(&filename))
            .with_size(file.size)
            .with_label(&file.filename);
        if !on_modrinth.contains(&version.id) {
            curseforge::check_file(&file.filename, &file.url, file.hashes.get("sha1").map(String::as_str))?;
            spec = spec.with_fallback_urls(curseforge::fallback_urls(&file.url));
        }
        if let Some(sha1) = file.hashes.get("sha1") {
            spec = spec.with_sha1(sha1.clone());
        }
        for (name, value) in curseforge::download_headers(&file.url) {
            spec = spec.with_header(name, value);
        }
        specs.push(spec);

        records.push(InstalledProject {
            project_id: version.project_id.clone(),
            version_id: version.id.clone(),
            title: project
                .map(|p| p.title.clone())
                .unwrap_or_else(|| version.name.clone()),
            icon_url: project.and_then(|p| p.icon_url.clone()),
            project_type,
            files: vec![filename],
            installed_at: Some(chrono::Utc::now().to_rfc3339()),
        });
    }

    if !specs.is_empty() {
        let attempted = specs.len();
        let retry = specs.clone();
        let (_, mut failed) = download_each(http.clone(), specs, concurrency, "modpack", sink.clone()).await;
        // One hiccup among hundreds of downloads shouldn't cost the player a mod.
        if !failed.is_empty() {
            log::info!("{} of the pack's files failed; trying them again", failed.len());
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let again: HashSet<PathBuf> = failed.into_iter().map(|(dest, _)| dest).collect();
            let specs = retry.into_iter().filter(|s| again.contains(&s.dest)).collect();
            failed = download_each(http.clone(), specs, concurrency, "modpack", sink.clone()).await.1;
        }
        // Nothing arrived: the connection is gone, not a few mods.
        if failed.len() == attempted {
            if let Some((_, error)) = failed.into_iter().next() {
                return Err(error);
            }
        } else {
            for (dest, error) in failed {
                let name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                log::warn!("Skipping CurseForge pack file {name}: {error}");
                // A failed download leaves no file; don't track it as installed.
                if let Some(at) = records.iter().position(|r| r.files.first() == Some(&name)) {
                    let record = records.remove(at);
                    let page = curseforge::modrinth_id_to_cf(&record.project_id)
                        .map(|id| format!(": https://www.curseforge.com/projects/{id}"))
                        .unwrap_or_default();
                    if let Some(version) = versions.iter().find(|v| v.id == record.version_id) {
                        missing.extend(fetch_by_hand(version, projects.get(&version.project_id)));
                    }
                    skipped.push(format!("{} ({name}){page}", record.title));
                } else {
                    skipped.push(name);
                }
            }
        }
    }

    Ok(CfInstall { records, skipped, missing })
}

/// Resolve one batch of file ids, trying a few times: a batch that stays lost would cost the pack up to
/// [`BATCH`] mods, so that stops the install instead.
async fn lookup(client: &CurseForgeClient, ids: &[i64]) -> Result<Vec<Version>> {
    let mut wait = 1;
    loop {
        match client.files_batch(ids).await {
            Ok(batch) => return Ok(batch),
            Err(error) => {
                log::warn!("CurseForge file lookup failed: {error}");
                if wait > 4 {
                    return Err(LauncherError::msg(
                        "CurseForge didn't return all of the pack's files. Check your connection and try again.",
                    ));
                }
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                wait *= 2;
            }
        }
    }
}

/// Files CurseForge gives no download for, found on Modrinth by their checksum, so it's the very same file.
/// Fills in their download and returns the ids of the versions that got one.
async fn fill_from_modrinth(client: &ModrinthClient, versions: &mut [Version]) -> HashSet<String> {
    let hashes: Vec<String> = versions
        .iter()
        .filter_map(|v| v.files.first())
        .filter(|f| f.url.is_empty())
        .filter_map(|f| f.hashes.get("sha1").cloned())
        .collect();
    if hashes.is_empty() {
        return HashSet::new();
    }
    match client.versions_from_hashes_batched(&hashes).await {
        Ok(found) => {
            let filled = use_modrinth(versions, &found);
            log::info!("{} of {} files CurseForge doesn't hand out are on Modrinth", filled.len(), hashes.len());
            filled
        }
        Err(error) => {
            log::warn!("couldn't look for the pack's files on Modrinth: {error}");
            HashSet::new()
        }
    }
}

/// The part of [`fill_from_modrinth`] that needs no network. `found` is keyed by SHA-1.
fn use_modrinth(versions: &mut [Version], found: &HashMap<String, Version>) -> HashSet<String> {
    let mut filled = HashSet::new();
    for version in versions {
        let Some(file) = version.files.first_mut().filter(|f| f.url.is_empty()) else { continue };
        let Some(sha1) = file.hashes.get("sha1").filter(|h| h.len() == 40) else { continue };
        let same = found.get(sha1).and_then(|v| {
            v.files.iter().find(|f| f.hashes.get("sha1").is_some_and(|h| h.eq_ignore_ascii_case(sha1)))
        });
        let Some(same) = same else { continue };
        let from_cdn = url::Url::parse(&same.url)
            .is_ok_and(|u| u.scheme() == "https" && u.host_str() == Some("cdn.modrinth.com") && u.port().is_none());
        if from_cdn {
            file.url = same.url.clone();
            filled.insert(version.id.clone());
        }
    }
    filled
}

/// What the player needs to fetch this file in their browser, when it can be recognised afterwards.
fn fetch_by_hand(version: &Version, project: Option<&Project>) -> Option<MissingFile> {
    let file = version.files.first()?;
    let sha1 = file.hashes.get("sha1").filter(|h| h.len() == 40)?;
    if !is_safe_filename(&file.filename) {
        return None;
    }
    let project = project?;
    Some(MissingFile {
        project_id: version.project_id.clone(),
        version_id: version.id.clone(),
        title: project.title.clone(),
        icon_url: project.icon_url.clone(),
        project_type: project.project_type.clone(),
        filename: file.filename.clone(),
        sha1: sha1.clone(),
        size: file.size,
        page: curseforge::download_page(project, &version.id)?,
    })
}

/// Find `wanted` files among the downloads in `folder`, or already in the instance, and put them in the
/// instance's folders. Files are recognised by size and checksum, so a browser's "(1)" doesn't matter and
/// nothing else is ever taken. The download itself stays where it is. Returns each file found and its name
/// in the instance.
pub fn place_missing(game_dir: &Path, wanted: &[MissingFile], folder: Option<&Path>) -> Vec<(MissingFile, String)> {
    let same = |path: &Path, file: &MissingFile| {
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == file.size)
            && sha1_of(path).is_some_and(|h| h.eq_ignore_ascii_case(&file.sha1))
    };
    let list = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    };
    let downloads = folder.map(list).unwrap_or_default();
    let mut placed = vec![];
    for file in wanted {
        if !is_safe_filename(&file.filename) {
            continue;
        }
        let dir = content_dir(game_dir, &file.project_type);
        // Added by hand already?
        if let Some(there) = list(&dir).iter().find(|p| same(p, file)) {
            if let Some(name) = there.file_name() {
                placed.push((file.clone(), name.to_string_lossy().to_string()));
                continue;
            }
        }
        let Some(download) = downloads.iter().find(|p| same(p, file)) else { continue };
        let dest = dir.join(&file.filename);
        let part = dir.join(format!("{}.part", file.filename));
        let put = std::fs::create_dir_all(&dir).is_ok()
            && destination_is_within(game_dir, &dest)
            && std::fs::copy(download, &part).is_ok()
            && same(&part, file)
            && std::fs::rename(&part, &dest).is_ok();
        if put {
            placed.push((file.clone(), file.filename.clone()));
        } else {
            let _ = std::fs::remove_file(&part);
            log::warn!("couldn't put {} into the instance", file.filename);
        }
    }
    placed
}

fn sha1_of(path: &Path) -> Option<String> {
    use sha1::{Digest, Sha1};
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha1::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(super::download::to_hex(&hasher.finalize()))
}

fn file_id(version: &Version) -> Option<i64> {
    version.id.rsplit(':').next()?.parse().ok()
}

/// A required manifest entry that can't be downloaded.
#[derive(Debug, PartialEq)]
struct Unavailable {
    project_id: i64,
    file_id: i64,
    /// The file name, when CurseForge told us one.
    name: Option<String>,
}

/// Required manifest files that weren't resolved, or were resolved without a
/// download URL or with a file name that isn't safe to write.
fn missing_files(manifest_files: &[CfManifestFile], versions: &[Version]) -> Vec<Unavailable> {
    let resolved: HashMap<i64, &Version> = versions.iter().filter_map(|v| Some((file_id(v)?, v))).collect();

    manifest_files
        .iter()
        .filter(|f| f.required)
        .filter_map(|f| {
            let file = resolved.get(&f.file_id).and_then(|v| v.files.first());
            let usable = file.is_some_and(|file| !file.url.is_empty() && is_safe_filename(&file.filename));
            (!usable).then(|| Unavailable {
                project_id: f.project_id,
                file_id: f.file_id,
                name: file.map(|file| file.filename.clone()),
            })
        })
        .collect()
}

/// One line naming a skipped file and where to get it by hand.
fn skipped_line(file: &Unavailable) -> String {
    let name = file.name.as_deref().unwrap_or("unknown file");
    format!(
        "{name} (project {}, file {}): https://www.curseforge.com/projects/{}",
        file.project_id, file.file_id, file.project_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_json(loader: &str) -> String {
        format!(
            r#"{{
                "minecraft": {{
                    "version": "1.21.1",
                    "modLoaders": [{{ "id": "{loader}", "primary": true }}]
                }},
                "manifestType": "minecraftModpack",
                "manifestVersion": 1,
                "name": "Test Pack",
                "version": "1.2.3",
                "author": "Tester",
                "files": [
                    {{ "projectID": 388172, "fileID": 8893488, "required": true }},
                    {{ "projectID": 306612, "fileID": 9171702 }}
                ],
                "overrides": "overrides"
            }}"#
        )
    }

    #[test]
    fn parses_manifest_and_defaults() {
        let m: CfManifest = serde_json::from_str(&manifest_json("fabric-0.16.9")).unwrap();

        assert_eq!(m.name, "Test Pack");
        assert_eq!(m.minecraft.version, "1.21.1");
        assert_eq!(m.files.len(), 2);
        assert!(m.files[0].required);
        assert!(m.files[1].required); // missing flag defaults to required
        assert_eq!(m.files[0].project_id, 388172);
        assert_eq!(m.files[1].file_id, 9171702);
    }

    #[test]
    fn parses_every_loader() {
        for (id, kind) in [
            ("fabric-0.16.9", LoaderKind::Fabric),
            ("forge-47.2.0", LoaderKind::Forge),
            ("neoforge-21.1.172", LoaderKind::NeoForge),
            ("quilt-0.26.3-beta.2", LoaderKind::Quilt),
            ("minecraft-1.21.1", LoaderKind::Vanilla),
            ("rift-1.7.10", LoaderKind::Vanilla),
        ] {
            let m: CfManifest = serde_json::from_str(&manifest_json(id)).unwrap();
            let (parsed, version) = m.loader_info();
            assert_eq!(parsed, kind, "loader id {id}");
            if kind == LoaderKind::Vanilla {
                assert_eq!(version, None, "loader id {id}");
            } else {
                assert!(version.is_some(), "loader id {id} should carry a version");
            }
        }
    }

    #[test]
    fn loader_version_keeps_dashes() {
        let m: CfManifest = serde_json::from_str(&manifest_json("quilt-0.26.3-beta.2")).unwrap();
        let (_, version) = m.loader_info();
        assert_eq!(version.as_deref(), Some("0.26.3-beta.2"));
    }

    fn resolved(project_id: i64, file_id: i64, filename: &str, url: &str) -> Version {
        Version {
            id: format!("cf:{project_id}:{file_id}"),
            project_id: format!("cf:{project_id}"),
            files: vec![crate::api::modrinth::VersionFile {
                hashes: HashMap::new(),
                url: url.into(),
                filename: filename.into(),
                primary: true,
                size: 1,
                file_type: None,
            }],
            ..Version::default()
        }
    }

    #[test]
    fn unresolved_or_undownloadable_required_files_are_reported() {
        let manifest_file = |project_id, file_id, required| CfManifestFile {
            project_id,
            file_id,
            required,
        };
        let files = vec![
            manifest_file(1, 10, true),  // fine
            manifest_file(2, 20, true),  // not returned by CurseForge
            manifest_file(3, 30, true),  // no download URL
            manifest_file(4, 40, false), // optional and missing: not reported
            manifest_file(5, 50, true),  // unsafe file name
        ];
        let versions = vec![
            resolved(1, 10, "a.jar", "https://edge.forgecdn.net/a.jar"),
            resolved(3, 30, "c.jar", ""),
            resolved(5, 50, "../e.jar", "https://edge.forgecdn.net/e.jar"),
        ];

        let missing = missing_files(&files, &versions);

        assert_eq!(
            missing,
            vec![
                Unavailable { project_id: 2, file_id: 20, name: None },
                Unavailable { project_id: 3, file_id: 30, name: Some("c.jar".into()) },
                Unavailable { project_id: 5, file_id: 50, name: Some("../e.jar".into()) },
            ]
        );
        assert_eq!(
            skipped_line(&missing[1]),
            "c.jar (project 3, file 30): https://www.curseforge.com/projects/3"
        );
        assert_eq!(
            skipped_line(&missing[0]),
            "unknown file (project 2, file 20): https://www.curseforge.com/projects/2"
        );
    }

    fn hashed(mut version: Version, sha1: &str) -> Version {
        version.files[0].hashes.insert("sha1".into(), sha1.into());
        version
    }

    #[test]
    fn the_same_file_on_modrinth_is_used() {
        let (a, b, c, d) = ("a".repeat(40), "b".repeat(40), "c".repeat(40), "d".repeat(40));
        let mut versions = vec![
            hashed(resolved(1, 10, "a.jar", ""), &a),
            hashed(resolved(2, 20, "b.jar", ""), &b), // not on Modrinth
            hashed(resolved(3, 30, "c.jar", "https://edge.forgecdn.net/c.jar"), &c), // CurseForge has it
            hashed(resolved(4, 40, "d.jar", ""), &d), // served from somewhere else
        ];
        let mut on_a = hashed(resolved(9, 9, "a-other-name.jar", "https://cdn.modrinth.com/data/x/a.jar"), &a);
        // The version's first file is another one: only the matching file will do.
        on_a.files.insert(0, hashed(resolved(9, 9, "sources.jar", "https://cdn.modrinth.com/data/x/s.jar"), &b).files.remove(0));
        let found = HashMap::from([
            (a.clone(), on_a),
            (c.clone(), hashed(resolved(9, 9, "c.jar", "https://cdn.modrinth.com/data/x/c.jar"), &c)),
            (d.clone(), hashed(resolved(9, 9, "d.jar", "https://cdn.modrinth.com.evil.example/d.jar"), &d)),
        ]);

        let filled = use_modrinth(&mut versions, &found);

        assert_eq!(filled, HashSet::from(["cf:1:10".to_string()]));
        assert_eq!(versions[0].files[0].url, "https://cdn.modrinth.com/data/x/a.jar");
        assert_eq!(versions[0].files[0].filename, "a.jar");
        assert_eq!(versions[1].files[0].url, "");
        assert_eq!(versions[2].files[0].url, "https://edge.forgecdn.net/c.jar");
        assert_eq!(versions[3].files[0].url, "");
    }

    #[test]
    fn a_modrinth_packs_left_out_list_is_read() {
        let game = std::env::temp_dir().join(format!("orbit-leftout-{}", uuid::Uuid::new_v4().simple()));
        assert!(left_out(&game).is_empty());
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods/there.jar"), "x").unwrap();
        std::fs::write(game.join("mods/off.jar.disabled"), "x").unwrap();
        let entry = |name: &str, url: &str| format!(r#"{{"displayName":"n","pattern":"{name}","url":"{url}","destination":"mods"}}"#);
        let page = "https://www.curseforge.com/minecraft/mc-mods/x/download/";
        std::fs::write(
            game.join(LEFT_OUT_LIST),
            format!(
                "[{}]",
                [
                    entry("there.jar", &format!("{page}1")),
                    entry("off.jar", &format!("{page}2")),
                    entry("needed.jar", &format!("{page}3")),
                    entry("again.jar", &format!("{page}3")),
                    entry("elsewhere.jar", "https://evil.example/minecraft/mc-mods/x/download/4"),
                    entry("../there.jar", &format!("{page}5")),
                    entry("odd.jar", "https://www.curseforge.com/minecraft/mc-mods/x"),
                ]
                .join(",")
            ),
        )
        .unwrap();
        assert_eq!(left_out(&game).iter().map(|f| f.file_id).collect::<Vec<_>>(), [3, 5]);
        std::fs::write(game.join(LEFT_OUT_LIST), "not json").unwrap();
        assert!(left_out(&game).is_empty());
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn finished_downloads_are_put_in_the_pack() {
        let base = std::env::temp_dir().join(format!("orbit-missing-{}", uuid::Uuid::new_v4().simple()));
        let (game, downloads) = (base.join("game"), base.join("downloads"));
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::create_dir_all(&downloads).unwrap();
        let wanted = |name: &str, kind: &str, body: &str| {
            let probe = base.join("probe");
            std::fs::write(&probe, body).unwrap();
            MissingFile {
                project_id: format!("cf:{name}"),
                version_id: format!("cf:1:{name}"),
                title: name.into(),
                icon_url: None,
                project_type: kind.into(),
                filename: name.into(),
                sha1: sha1_of(&probe).unwrap(),
                size: body.len() as u64,
                page: String::new(),
            }
        };
        let list = vec![
            wanted("one.jar", "mod", "first"),
            wanted("pack.zip", "resourcepack", "second"),
            wanted("same-size.jar", "mod", "third"),
            wanted("by-hand.jar", "mod", "fourth!"),
            wanted("../out.jar", "mod", "fifth!!!"),
            wanted("late.jar", "mod", "not here yet"),
        ];
        std::fs::write(downloads.join("one (1).jar"), "first").unwrap();
        std::fs::write(downloads.join("pack.zip"), "second").unwrap();
        std::fs::write(downloads.join("same-size.jar"), "other").unwrap(); // right name and size, wrong file
        std::fs::write(game.join("mods/renamed.jar"), "fourth!").unwrap();
        std::fs::write(downloads.join("out.jar"), "fifth!!!").unwrap();

        let placed: Vec<(String, String)> =
            place_missing(&game, &list, Some(&downloads)).into_iter().map(|(f, name)| (f.title, name)).collect();

        assert_eq!(
            placed,
            [("one.jar", "one.jar"), ("pack.zip", "pack.zip"), ("by-hand.jar", "renamed.jar")]
                .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        assert_eq!(std::fs::read_to_string(game.join("mods/one.jar")).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(game.join("resourcepacks/pack.zip")).unwrap(), "second");
        assert!(!game.join("mods/same-size.jar").exists());
        assert!(!base.join("game/out.jar").exists());
        assert!(downloads.join("one (1).jar").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_modloaders_means_vanilla() {
        let json = r#"{
            "minecraft": { "version": "1.21.1", "modLoaders": [] },
            "name": "Bare",
            "files": []
        }"#;
        let m: CfManifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.loader_info(), (LoaderKind::Vanilla, None));
        assert_eq!(m.overrides, "overrides");
    }
}
