//! `project/find` (R7.P, D-053): the project a request names. OpenChef remembers the
//! folders tasks ran in and looks through the project folders on disk (`[workspace]
//! roots`, two levels deep), so "continue openchef" works from the home folder too.
//! Names match the way people type them: any case, Turkish letters folded (`ı`→`i`),
//! a suffix after the name (`openchef'e`, `sahabookta`) and names written as several
//! words (`yurdum yanımda` → `YurdumYanimda`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use openchef_api::{FindProjectParams, METHOD_PROJECT_FIND, ProjectWire, ProjectsWire};
use openchef_engine::service::Service;
use openchef_runtime::linerpc::RpcError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::Method;
use crate::tasks::{decode, encode, rpc_err};

/// How many remembered folders are read for one search.
const MEMORY: u32 = 200;
/// How many projects one answer names.
const ANSWER: usize = 5;
/// How many directory entries one disk scan reads before it stops.
const SCAN_LIMIT: usize = 5_000;
/// How long a scan of the roots answers again: a search as the user types reuses it
/// instead of reading the roots for every keystroke (#206).
const SCAN_FRESH: std::time::Duration = std::time::Duration::from_secs(30);
/// A word may carry this many letters after a project's name (`openchef'e`, `odakta`).
const SUFFIX: usize = 4;
/// A name shorter than this only matches a whole word.
const MIN_SUFFIXED: usize = 4;
/// Folders that are never projects themselves and too big to look into.
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "vendor",
    "Library",
    "Applications",
    "Pictures",
    "Movies",
    "Music",
];
/// Files or folders that make a folder a project.
const MARKERS: &[&str] = &[
    ".git",
    "package.json",
    "Cargo.toml",
    "go.mod",
    "pyproject.toml",
    "requirements.txt",
    "pom.xml",
    "build.gradle",
    "Package.swift",
    "Gemfile",
    "composer.json",
    "CMakeLists.txt",
    "Makefile",
    "README.md",
];
/// Name parts too common to point at one project on their own.
const GENERIC: &[&str] = &[
    "project",
    "proje",
    "projesi",
    "app",
    "apps",
    "test",
    "tests",
    "server",
    "client",
    "backend",
    "frontend",
    "admin",
    "mobile",
    "web",
    "api",
    "core",
    "main",
    "demo",
    "sample",
    "example",
    "template",
    "system",
    "sistem",
    "uygulama",
    "odev",
    "code",
    "docs",
    "github",
    "claude",
    "agent",
    "tool",
    "tools",
    "utils",
    "common",
    "shared",
    "service",
    "manager",
    "script",
    "scripts",
    "deneme",
    "denemeler",
    "final",
    "yeni",
    "eski",
];

/// How strongly a request names a project.
const STRONG: u32 = 100;
const ALL_PARTS: u32 = 60;
const ONE_PART: u32 = 30;
const PATH: u32 = 1_000;
const REMEMBERED: u32 = 15;

/// A folder tasks ran in.
#[derive(Debug, Clone)]
pub(crate) struct Known {
    pub(crate) path: PathBuf,
    pub(crate) tasks: u32,
    pub(crate) last_used: String,
}

/// Finds the project a request names (D-053), for `project/find` and Chef's
/// `find_project` (D-089): the folders tasks ran in and the projects under `roots`.
pub(crate) struct Finder {
    service: Service,
    roots: Arc<Vec<PathBuf>>,
    home: Option<PathBuf>,
    cache: Arc<ScanCache>,
}

impl Finder {
    /// A finder over `service`'s memory and the project `roots` (`~/` expanded).
    pub(crate) fn new(service: Service, roots: &[String]) -> Self {
        let home = std::env::home_dir();
        let roots = Arc::new(roots.iter().map(|r| expand(r, home.as_deref())).collect());
        Self {
            service,
            roots,
            home,
            cache: Arc::new(ScanCache::default()),
        }
    }

    /// The projects `text` names, best first, seen from `cwd`; an empty text lists the
    /// remembered ones.
    ///
    /// # Errors
    ///
    /// Store failures, or a scan that did not finish.
    pub(crate) async fn find(
        &self,
        text: String,
        cwd: PathBuf,
    ) -> Result<Vec<ProjectWire>, RpcError> {
        let known = remembered(&self.service).await?;
        let (roots, home, cache) = (
            Arc::clone(&self.roots),
            self.home.clone(),
            Arc::clone(&self.cache),
        );
        tokio::task::spawn_blocking(move || {
            if text.trim().is_empty() {
                return listed(&known);
            }
            let disk = cache.get(Instant::now(), || scan(&roots));
            rank(&text, &cwd, home.as_deref(), &roots, &known, &disk)
        })
        .await
        .map_err(|e| RpcError::server(format!("project search: {e}")))
    }
}

/// The `project/find` method over `finder`.
pub(crate) fn project_methods(finder: Arc<Finder>) -> HashMap<String, Method> {
    let mut methods: HashMap<String, Method> = HashMap::new();
    methods.insert(
        METHOD_PROJECT_FIND.into(),
        Arc::new(move |_conn, params, _cancel| {
            let finder = Arc::clone(&finder);
            Box::pin(async move {
                let p: FindProjectParams = decode(params)?;
                let found = finder.find(p.text, PathBuf::from(p.cwd)).await?;
                encode(&ProjectsWire { projects: found })
            })
        }),
    );
    methods
}

async fn remembered(service: &Service) -> Result<Vec<Known>, RpcError> {
    let rows = service.folders(MEMORY).await.map_err(|e| rpc_err(&e))?;
    Ok(rows
        .into_iter()
        .map(|r| Known {
            path: r.path,
            tasks: r.tasks,
            last_used: r
                .last_used
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
        })
        .collect())
}

/// `~/x` under `home`; other paths as given.
pub(crate) fn expand(p: &str, home: Option<&Path>) -> PathBuf {
    match (
        p.strip_prefix("~/").or_else(|| (p == "~").then_some("")),
        home,
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// The remembered folders that still exist, most recent first.
fn listed(known: &[Known]) -> Vec<ProjectWire> {
    known
        .iter()
        .filter(|k| k.path.is_dir())
        .map(|k| wire(&k.path, Some(k)))
        .collect()
}

fn wire(path: &Path, known: Option<&Known>) -> ProjectWire {
    ProjectWire {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        tasks: known.map_or(0, |k| k.tasks),
        last_used: known.map(|k| k.last_used.clone()),
    }
}

/// The last scan of the roots and when it was made. A small leaf value, never held
/// across `.await` (D-030); the scan itself runs outside the lock.
#[derive(Default)]
struct ScanCache(Mutex<Option<(Instant, Arc<Vec<PathBuf>>)>>);

impl ScanCache {
    /// The last scan while it is fresh, else a new one from `scan`.
    fn get(&self, now: Instant, scan: impl FnOnce() -> Vec<PathBuf>) -> Arc<Vec<PathBuf>> {
        if let Some((at, disk)) = &*self.0.lock().unwrap_or_else(PoisonError::into_inner)
            && now.saturating_duration_since(*at) < SCAN_FRESH
        {
            return Arc::clone(disk);
        }
        let disk = Arc::new(scan());
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((now, Arc::clone(&disk)));
        disk
    }
}

/// The projects under `roots`: every folder directly in a root, and the projects one
/// level further down. Hidden and bulky folders are skipped; the scan stops after
/// [`SCAN_LIMIT`] entries.
pub(crate) fn scan(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut budget = SCAN_LIMIT;
    let mut seen = HashSet::new();
    for root in roots {
        for child in subfolders(root, &mut budget) {
            let project = is_project(&child);
            if seen.insert(canonical(&child)) {
                out.push(child.clone());
            }
            if project {
                continue;
            }
            for grandchild in subfolders(&child, &mut budget) {
                if is_project(&grandchild) && seen.insert(canonical(&grandchild)) {
                    out.push(grandchild);
                }
            }
        }
    }
    out
}

fn subfolders(dir: &Path, budget: &mut usize) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || SKIP.contains(&name.as_str()) {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            out.push(path);
        }
    }
    out
}

fn is_project(dir: &Path) -> bool {
    MARKERS.iter().any(|m| dir.join(m).exists())
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Lower case, Turkish letters folded to ASCII, everything but letters and digits a
/// space.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        // `İ` lowers to `i` plus a combining dot.
        .filter(|c| *c != '\u{307}')
        .map(|c| match c {
            'ı' | 'i' => 'i',
            'ş' => 's',
            'ğ' => 'g',
            'ü' => 'u',
            'ö' => 'o',
            'ç' => 'c',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect()
}

/// A folder name's parts: `YurdumYanimda`, `yurdum-yanimda` and `yurdum_yanimda` all
/// give `yurdum`, `yanimda`.
fn parts(name: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(name.len() + 4);
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_uppercase() && prev_lower {
            spaced.push(' ');
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        spaced.push(c);
    }
    fold(&spaced)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Whether `word` is `name`, or `name` with a short suffix (`openchefe`).
fn names(word: &str, name: &str) -> bool {
    if word == name {
        return true;
    }
    name.chars().count() >= MIN_SUFFIXED
        && word.strip_prefix(name).is_some_and(|rest| {
            rest.chars().count() <= SUFFIX && rest.chars().all(char::is_alphabetic)
        })
}

/// How strongly `words` name a folder called `name`; 0 when they do not.
fn score(name: &str, words: &[String]) -> u32 {
    let parts = parts(name);
    let compact: String = parts.concat();
    if compact.chars().count() < 3 {
        return 0;
    }
    if words.iter().any(|w| names(w, &compact)) {
        return STRONG;
    }
    // Written as several words: `yurdum yanımda'da`.
    for len in 2..=parts.len().min(words.len()) {
        for window in words.windows(len) {
            if names(&window.concat(), &compact) {
                return STRONG;
            }
        }
    }
    let significant: Vec<&String> = parts.iter().filter(|p| p.chars().count() >= 3).collect();
    let found = |p: &&String| words.iter().any(|w| names(w, p));
    if significant.len() > 1 && significant.iter().all(found) {
        return ALL_PARTS;
    }
    if significant
        .iter()
        .filter(|p| p.chars().count() >= 5 && !GENERIC.contains(&p.as_str()))
        .any(found)
    {
        return ONE_PART;
    }
    0
}

/// The folders an existing `~/…` or absolute path in `text` names.
fn paths_in(text: &str, home: Option<&Path>) -> Vec<PathBuf> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c: char| ",.;:!?\"'()`".contains(c)))
        .filter(|w| w.starts_with("~/") || Path::new(w).is_absolute())
        .map(|w| expand(w, home))
        .filter(|p| p.is_dir() && p.parent().is_some())
        .collect()
}

/// The projects `text` names, best first: paths it spells out, then remembered and
/// found folders by how strongly they are named; a remembered folder wins a tie, then
/// the more used one. `cwd` and the folders around it are never offered. Inside a
/// project only a name spelled out or a path counts: a request about the work at hand
/// must not ask about another project sharing a word with it. Partial matches count
/// from the home folder, the root, or a folder of projects (`roots`).
pub(crate) fn rank(
    text: &str,
    cwd: &Path,
    home: Option<&Path>,
    roots: &[PathBuf],
    known: &[Known],
    disk: &[PathBuf],
) -> Vec<ProjectWire> {
    let words: Vec<String> = fold(text).split_whitespace().map(str::to_owned).collect();
    let here = canonical(cwd);
    let by_path: HashMap<PathBuf, &Known> = known.iter().map(|k| (canonical(&k.path), k)).collect();
    let mut scored: Vec<(u32, u32, PathBuf)> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |path: &Path, base: u32| {
        let key = canonical(path);
        // The user is already in it (or in one of its folders).
        if !path.is_dir() || here.starts_with(&key) || !seen.insert(key.clone()) {
            return;
        }
        let k = by_path.get(&key);
        let bonus = if k.is_some() { REMEMBERED } else { 0 };
        scored.push((base + bonus, k.map_or(0, |k| k.tasks), path.to_path_buf()));
    };
    for p in paths_in(text, home) {
        add(&p, PATH);
    }
    for k in known {
        let s = k
            .path
            .file_name()
            .map_or(0, |n| score(&n.to_string_lossy(), &words));
        if s > 0 {
            add(&k.path, s);
        }
    }
    for p in disk {
        let s = p
            .file_name()
            .map_or(0, |n| score(&n.to_string_lossy(), &words));
        if s > 0 {
            add(p, s);
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    // A folder named outright, the user's own included, hides the ones only sharing a
    // part of its name.
    let here_named = cwd
        .file_name()
        .is_some_and(|n| score(&n.to_string_lossy(), &words) >= STRONG);
    let loose = here.parent().is_none()
        || home.is_some_and(|h| canonical(h) == here)
        || roots.iter().any(|r| canonical(r) == here);
    let floor = if !loose || here_named || scored.first().is_some_and(|s| s.0 >= STRONG) {
        STRONG
    } else {
        0
    };
    scored
        .into_iter()
        .filter(|s| s.0 >= floor)
        .take(ANSWER)
        .map(|(_, _, p)| wire(&p, by_path.get(&canonical(&p)).copied()))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use std::path::{Path, PathBuf};

    use super::{Known, fold, parts, rank, scan, score};

    fn words(s: &str) -> Vec<String> {
        fold(s).split_whitespace().map(str::to_owned).collect()
    }

    /// #206: searches while the user types reuse one scan; after [`SCAN_FRESH`] the
    /// roots are read again.
    #[test]
    fn a_fresh_scan_is_reused() {
        let cache = super::ScanCache::default();
        let scans = std::cell::Cell::new(0);
        let scan = || {
            scans.set(scans.get() + 1);
            vec![PathBuf::from("/p")]
        };
        let t0 = std::time::Instant::now();
        assert_eq!(*cache.get(t0, scan), [PathBuf::from("/p")]);
        let _again = cache.get(t0 + super::SCAN_FRESH / 2, scan);
        assert_eq!(scans.get(), 1, "reused while fresh");
        let _later = cache.get(t0 + super::SCAN_FRESH, scan);
        assert_eq!(scans.get(), 2, "read again once stale");
    }

    #[test]
    fn names_match_the_way_people_type_them() {
        let strong = [
            ("openchef", "openchefe devam"),
            ("openchef", "openchef'e devam et"),
            ("openchef", "OPENCHEF'in testleri"),
            ("SahaBook", "sahabookta rezervasyon hatası"),
            ("YurdumYanimda", "yurdum yanımda'da besin değerleri"),
            ("yurdum-yanimda", "Yurdum Yanımda uygulaması"),
            ("Ilham", "İlham'a widget ekle"),
            ("odak", "odak projesini aç"),
        ];
        for (name, text) in strong {
            assert_eq!(
                score(name, &words(text)),
                super::STRONG,
                "{name} in {text:?}"
            );
        }
        assert_eq!(
            score("kutuphane-otomasyonu", &words("kütüphane ödevine bak")),
            super::ONE_PART
        );
        assert_eq!(
            score("vtys-lab", &words("vtys lab teslimi")),
            super::STRONG,
            "written as two words"
        );
        let none = [
            ("web", "website düzelt"),
            ("app", "uygulama açılmıyor"),
            ("claude-paket", "claude ile konuş"),
            ("openchef", "open the chef"),
            ("ab", "make ab faster"),
        ];
        for (name, text) in none {
            assert_eq!(score(name, &words(text)), 0, "{name} in {text:?}");
        }
    }

    #[test]
    fn folder_names_split_into_parts() {
        assert_eq!(parts("YurdumYanimda"), ["yurdum", "yanimda"]);
        assert_eq!(parts("kutuphane_otomasyonu"), ["kutuphane", "otomasyonu"]);
        assert_eq!(parts("Ilham-k1"), ["ilham", "k1"]);
    }

    fn mkdir(p: &Path) -> PathBuf {
        std::fs::create_dir_all(p).unwrap();
        p.canonicalize().unwrap()
    }

    #[test]
    fn inside_a_project_only_a_spelled_out_name_asks() {
        let dir = tempfile::tempdir().unwrap();
        let root = mkdir(&dir.path().join("GitHub"));
        let here = mkdir(&root.join("openchef"));
        mkdir(&root.join("Script_deneme"));
        let kutuphane = mkdir(&root.join("kutuphane-otomasyonu"));
        let sahabook = mkdir(&root.join("sahabook"));
        let home = dir.path().canonicalize().unwrap();
        let disk = scan(std::slice::from_ref(&root));
        let ask = |text: &str, cwd: &Path| {
            rank(
                text,
                cwd,
                Some(&home),
                std::slice::from_ref(&root),
                &[],
                &disk,
            )
        };
        assert_eq!(
            ask("add a shell script greet.sh", &here),
            [],
            "a common word never asks"
        );
        assert_eq!(
            ask("kütüphane ödevine bak", &here),
            [],
            "nor does a partial match"
        );
        assert_eq!(
            ask("sahabook'taki hatayı düzelt", &here)[0].path,
            sahabook.to_string_lossy()
        );
        assert_eq!(
            ask("kütüphane ödevine bak", &root)[0].path,
            kutuphane.to_string_lossy(),
            "from the folder of projects a partial match asks"
        );
    }

    #[test]
    fn disk_and_memory_rank_together() {
        let dir = tempfile::tempdir().unwrap();
        let root = mkdir(&dir.path().join("GitHub"));
        let openchef = mkdir(&root.join("openchef"));
        std::fs::create_dir(openchef.join(".git")).unwrap();
        let go = mkdir(&root.join("openchef-go"));
        std::fs::create_dir(go.join(".git")).unwrap();
        let docs = mkdir(&dir.path().join("Documents"));
        let deep = mkdir(&docs.join("Okul").join("vtys-lab"));
        std::fs::write(deep.join("README.md"), "").unwrap();
        mkdir(&docs.join("Okul").join("notlar"));
        let elsewhere = mkdir(&dir.path().join("work").join("sahabook"));

        let disk = scan(&[root.clone(), docs.clone(), dir.path().join("missing")]);
        assert!(disk.contains(&openchef) && disk.contains(&go));
        assert!(disk.contains(&deep), "a project two levels down");
        assert!(
            !disk.iter().any(|p| p.ends_with("notlar")),
            "a plain folder two levels down is not a project"
        );

        let home = dir.path().canonicalize().unwrap();
        let known = [Known {
            path: elsewhere.clone(),
            tasks: 3,
            last_used: "2026-12-01T10:00:00Z".into(),
        }];
        let got = rank("openchef'e devam", &home, Some(&home), &[], &known, &disk);
        assert_eq!(got[0].path, openchef.to_string_lossy());
        assert!(got.len() == 1, "openchef-go is not named: {got:?}");

        let got = rank(
            "sahabook'ta hata var",
            &home,
            Some(&home),
            &[],
            &known,
            &disk,
        );
        assert_eq!(
            got[0].path,
            elsewhere.to_string_lossy(),
            "from memory alone"
        );
        assert_eq!(got[0].tasks, 3);

        let got = rank("vtys lab teslimi", &home, Some(&home), &[], &known, &disk);
        assert_eq!(got[0].path, deep.to_string_lossy());

        let got = rank(
            "openchef testleri",
            &openchef,
            Some(&home),
            &[],
            &known,
            &disk,
        );
        assert_eq!(got, [], "never the folder the user is in");

        let spelled = format!("{} içinde çalış", go.display());
        assert_eq!(
            rank(&spelled, &home, Some(&home), &[], &known, &disk)[0].path,
            go.to_string_lossy()
        );

        assert_eq!(
            rank("nothing here", &home, Some(&home), &[], &known, &disk),
            []
        );

        assert_eq!(
            rank("split it 3 / 4", &home, Some(&home), &[], &known, &disk),
            [],
            "a bare root is not a project"
        );
        let dotted = format!("look at {}.", openchef.display());
        assert_eq!(
            rank(&dotted, &home, Some(&home), &[], &known, &disk)[0].path,
            openchef.to_string_lossy(),
            "a path at the end of a sentence"
        );
    }
}
