//! Updating Cutaway from inside the app (the Mac and Windows apps).
//!
//! The new version for this computer is downloaded from the release, checked
//! against the release's fingerprints (SHA256SUMS.txt), unpacked beside the
//! app and run once (`--version`) to make sure it starts. When Cutaway
//! closes, a small helper (a shell script on the Mac, PowerShell on Windows)
//! waits for it to finish, moves the old version aside, puts the new one in
//! its place and, for "Restart to update", opens it. The old version is kept
//! until the new one has been running for a few seconds: if the new one
//! closes before then (or, on Windows, gets stuck starting), the helper puts
//! the old one back and opens that.

use crate::util::LockExt;
use super::update::Release;
use crate::engine::Waker;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The release's fingerprints file.
pub const SUMS: &str = "SHA256SUMS.txt";
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
/// How long a new version has to run before it counts as started properly.
pub const SETTLE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
}

impl Platform {
    pub fn this() -> Option<Platform> {
        if cfg!(target_os = "macos") {
            Some(Platform::Mac)
        } else if cfg!(windows) {
            Some(Platform::Windows)
        } else {
            None
        }
    }

    /// The release's download for this platform.
    pub fn asset_name(self, version: &str) -> String {
        match self {
            Platform::Mac => format!("Cutaway-{version}-macos-arm64.zip"),
            Platform::Windows => format!("Cutaway-{version}-windows-x64.zip"),
        }
    }

    /// What the download holds: the app (Mac) or the Cutaway folder (Windows).
    fn item_name(self) -> &'static str {
        match self {
            Platform::Mac => "Cutaway.app",
            Platform::Windows => "Cutaway",
        }
    }

    /// The program inside it.
    fn program(self, item: &Path) -> PathBuf {
        match self {
            Platform::Mac => item.join("Contents").join("MacOS").join("Cutaway"),
            Platform::Windows => item.join("Cutaway.exe"),
        }
    }
}

/// Where this copy of Cutaway is, and where its updates are prepared.
#[derive(Clone, Debug, PartialEq)]
pub struct Install {
    pub platform: Platform,
    /// What's replaced: Cutaway.app on a Mac, the Cutaway folder on Windows.
    pub item: PathBuf,
    /// Updates are unpacked here, and the old version kept until the new one
    /// has started (on the same drive as the app on Windows).
    pub work: PathBuf,
}

impl Install {
    /// From the program's path. `support` is Cutaway's folder in Application
    /// Support (where a Mac's updates are prepared).
    pub fn of(platform: Platform, exe: &Path, support: &Path) -> Result<Install, String> {
        match platform {
            Platform::Mac => {
                let item = exe.ancestors().find(|a| a.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))).ok_or("this copy of Cutaway isn't the app (it runs from a build)")?;
                Ok(Install { platform, item: item.to_path_buf(), work: support.join("Updates") })
            }
            Platform::Windows => {
                let dir = exe.parent().ok_or("this copy of Cutaway isn't in a folder")?;
                let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let built = dir.file_name().is_some_and(|n| n == "release" || n == "debug" || n == "dist") && dir.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "target");
                if !name.eq_ignore_ascii_case("Cutaway.exe") || built {
                    return Err("this copy of Cutaway runs from a build, not the download".into());
                }
                Ok(Install { platform, item: dir.to_path_buf(), work: dir.join(".update") })
            }
        }
    }

    /// Where this copy is (whether or not it can replace itself).
    pub fn here() -> Result<Install, String> {
        let platform = Platform::this().ok_or("updating from inside Cutaway is for the Mac and Windows apps")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let support = crate::config::default_config_path().parent().map(Path::to_path_buf).unwrap_or_default();
        Install::of(platform, &exe, &support)
    }

    /// This copy, if it can replace itself (and why not, if it can't).
    pub fn this() -> Result<Install, String> {
        let me = Install::here()?;
        let need: Vec<PathBuf> = match me.platform {
            // Moving the app needs its folder and the app itself.
            Platform::Mac => vec![me.item.parent().map(Path::to_path_buf).unwrap_or_default(), me.item.clone()],
            Platform::Windows => vec![me.item.clone()],
        };
        if let Some(dir) = need.iter().find(|d| !writable(d)) {
            return Err(match me.platform {
                Platform::Windows => format!("Cutaway can't change {} from this account. Move the Cutaway folder somewhere of your own, like Documents or the Desktop, and it can update itself again", dir.display()),
                Platform::Mac => format!("Cutaway isn't allowed to change {} from this account (an administrator can update it, or download it from the Releases page)", dir.display()),
            });
        }
        Ok(me)
    }

    fn record(&self) -> PathBuf {
        self.work.join("pending.json")
    }

    /// Where the old version goes while the new one proves itself.
    fn previous(&self) -> PathBuf {
        self.work.join("previous")
    }

    pub fn log(&self) -> PathBuf {
        self.work.join("update.log")
    }

    fn staging(&self, version: &str) -> PathBuf {
        self.work.join(version)
    }

    fn started(&self, version: &str) -> PathBuf {
        self.work.join(format!("started-{version}"))
    }

    fn rolled_back(&self, version: &str) -> PathBuf {
        self.work.join(format!("rolled-back-{version}"))
    }

    /// There once Windows' helper has begun to move things: from then on,
    /// what's in `previous` is the version this update replaces.
    fn moving(&self, version: &str) -> PathBuf {
        self.work.join(format!("moving-{version}"))
    }

    /// Windows' helper is at work: it keeps this file open so nobody else can
    /// (32: ERROR_SHARING_VIOLATION).
    fn helper_busy(&self) -> bool {
        self.platform == Platform::Windows && std::fs::OpenOptions::new().write(true).open(self.work.join("busy")).is_err_and(|e| e.raw_os_error() == Some(32))
    }
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".cutaway-write-test-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// A new version unpacked and ready to go in.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub version: String,
    /// The new Cutaway.app, or the new Cutaway folder.
    pub new_item: PathBuf,
}

/// The fingerprint `SHA256SUMS.txt` gives for `name`.
pub fn expected_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

pub fn sha256(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download the release for this computer, check it, unpack it and make
/// sure it starts.
pub fn prepare(release: &Release, me: &Install, cancel: &AtomicBool, progress: &mut dyn FnMut(u64, Option<u64>), downloaded: &mut dyn FnMut()) -> Result<Staged> {
    let name = me.platform.asset_name(&release.version);
    let zip = release.assets.iter().find(|a| a.name == name).ok_or_else(|| anyhow!("this release has no download for this computer"))?;
    let sums = release.assets.iter().find(|a| a.name == SUMS).ok_or_else(|| anyhow!("this release has no fingerprints to check a download against"))?;
    let dir = me.staging(&release.version);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't make {}", dir.display()))?;
    let sums_file = super::fetch::fetch(&sums.url, &dir.join(SUMS), b"", "GitHub", "the release's fingerprints", cancel, &mut |_, _| {})?;
    // Signed by Cutaway's maker (once updates are signed): see signing.rs.
    let sums_bytes = std::fs::read(&sums_file).unwrap_or_default();
    let sig = match release.assets.iter().find(|a| a.name == super::signing::SIG) {
        Some(a) if super::signing::required() => {
            let f = super::fetch::fetch(&a.url, &dir.join(super::signing::SIG), b"", "GitHub", "the update's signature", cancel, &mut |_, _| {})?;
            Some(std::fs::read_to_string(&f).unwrap_or_default())
        }
        _ => None,
    };
    super::signing::verify(&sums_bytes, sig.as_deref())?;
    let want = expected_sum(&String::from_utf8_lossy(&sums_bytes), &name).ok_or_else(|| anyhow!("the release's fingerprints don't list {name}"))?;
    let file = super::fetch::fetch(&zip.url, &dir.join(&name), ZIP_MAGIC, "GitHub", "the update", cancel, progress)?;
    downloaded();
    if sha256(&file)? != want {
        let _ = std::fs::remove_file(&file);
        bail!("the download doesn't match the release's fingerprint, so it wasn't used");
    }
    let into = dir.join("new");
    let new_item = into.join(me.platform.item_name());
    let program = me.platform.program(&new_item);
    let unpacked = unpack(&file, &into);
    // (Windows' own unzipper, if tar didn't manage.)
    #[cfg(windows)]
    let unpacked = if unpacked.is_err() || !program.is_file() { expand_archive(&file, &into) } else { unpacked };
    unpacked?;
    let _ = std::fs::remove_file(&file);
    if !program.is_file() {
        bail!("the download doesn't hold {}", me.platform.item_name());
    }
    check_starts(&program, &release.version)?;
    if me.platform == Platform::Windows {
        note_unpacked(&new_item, &dir.join("unpacked.txt"))?;
    }
    Ok(Staged { version: release.version.clone(), new_item })
}

/// The names of the new version's files: Windows' helper makes sure they're all
/// still there before it lets go of the old one, since antivirus can take one
/// in the hours before Cutaway is closed.
fn note_unpacked(item: &Path, list: &Path) -> Result<()> {
    fn files(dir: &Path, top: &Path, out: &mut String) -> Result<()> {
        for e in std::fs::read_dir(dir)? {
            let p = e?.path();
            if p.is_dir() {
                files(&p, top, out)?;
            } else {
                out.push_str(&p.strip_prefix(top)?.to_string_lossy());
                out.push('\n');
            }
        }
        Ok(())
    }
    let mut out = String::new();
    files(item, item, &mut out)?;
    Ok(std::fs::write(list, out)?)
}

/// Unpack a zip with the system's own tool: ditto on a Mac (it keeps the
/// app's links and attributes), tar on Windows, unzip elsewhere.
pub fn unpack(zip: &Path, into: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into).with_context(|| format!("couldn't make {}", into.display()))?;
    let mut c = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/ditto");
        c.arg("-x").arg("-k").arg(zip).arg(into);
        c
    } else if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        let mut c = Command::new(root.join("System32").join("tar.exe"));
        c.arg("-x").arg("-f").arg(zip).arg("-C").arg(into);
        c
    } else {
        let mut c = Command::new("unzip");
        c.arg("-q").arg(zip).arg("-d").arg(into);
        c
    };
    quiet(&mut c);
    let out = c.stdin(Stdio::null()).output().context("couldn't unpack the update")?;
    if !out.status.success() {
        bail!("couldn't unpack the update ({})", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Windows' own PowerShell (5.1), by its full path: PATH may not have it.
#[cfg(windows)]
fn windows_powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe")
}

/// Unpack with PowerShell's Expand-Archive.
#[cfg(windows)]
fn expand_archive(zip: &Path, into: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into)?;
    let mut c = Command::new(windows_powershell());
    c.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!("Expand-Archive -LiteralPath {} -DestinationPath {} -Force", ps(zip), ps(into)));
    quiet(&mut c);
    let out = c.stdin(Stdio::null()).output().context("couldn't unpack the update")?;
    if !out.status.success() {
        bail!("couldn't unpack the update ({})", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// No console window for helpers on Windows.
fn quiet(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = c;
}

/// Run the new version once (`--version`): it has to start and say it's the
/// version expected.
pub fn check_starts(program: &Path, version: &str) -> Result<()> {
    let mut c = Command::new(program);
    c.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    quiet(&mut c);
    let mut child = c.spawn().context("the new version didn't start")?;
    let until = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the new version didn't answer");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    if !status.success() || !out.contains(version) {
        bail!("the new version didn't start properly ({})", out.trim());
    }
    Ok(())
}

/// What the helper is asked to do.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Record {
    from: String,
    to: String,
    relaunch: bool,
    /// It's been said how it went, but not everything's back in its place yet.
    #[serde(default)]
    told: bool,
}

/// The helper's instructions: everything it needs, written into the script.
#[derive(Clone, Debug)]
pub struct Swap {
    /// The Cutaway to wait for.
    pub pid: u32,
    pub item: PathBuf,
    pub new_item: PathBuf,
    /// The old version is moved here (the old app on a Mac; a folder the
    /// old files go into on Windows).
    pub previous: PathBuf,
    /// Written by the new version once it has run for a while.
    pub started: PathBuf,
    /// Written by the helper when it had to put the old version back.
    pub rolled_back: PathBuf,
    /// Written by Windows' helper just before the first thing moves.
    pub moving: PathBuf,
    pub log: PathBuf,
    /// Open the new version afterwards (and watch that it starts).
    pub relaunch: bool,
    /// Script code that opens the app and waits for it to close (Mac), or
    /// opens it and gives its process (Windows).
    pub launch: String,
    /// Script code that opens the app without waiting (after going back).
    pub launch_old: String,
}

impl Swap {
    pub fn new(me: &Install, staged: &Staged, pid: u32, relaunch: bool) -> Swap {
        let item = me.item.clone();
        let (launch, launch_old) = match me.platform {
            Platform::Mac => (format!("open -W {}", sh(&item)), format!("open {}", sh(&item))),
            Platform::Windows => {
                let (exe, dir) = (ps(&item.join("Cutaway.exe")), ps(&no_wildcards(&item)));
                (format!("Start-Process -FilePath {exe} -WorkingDirectory {dir} -PassThru"), format!("$null = Start-Process -FilePath {exe} -WorkingDirectory {dir}"))
            }
        };
        Swap {
            pid,
            previous: match me.platform {
                Platform::Mac => me.previous().join("Cutaway.app"),
                Platform::Windows => me.previous(),
            },
            item,
            new_item: staged.new_item.clone(),
            started: me.started(&staged.version),
            rolled_back: me.rolled_back(&staged.version),
            moving: me.moving(&staged.version),
            log: me.log(),
            relaunch,
            launch,
            launch_old,
        }
    }

    /// The Mac's helper (POSIX shell).
    pub fn shell_script(&self) -> String {
        let relaunch = if self.relaunch { 1 } else { 0 };
        format!(
            r#"#!/bin/sh
# Cutaway's updater, written by Cutaway: it waits for Cutaway to close, puts
# the new version in place and, if asked, opens it. Safe to delete.
PID={pid}
ITEM={item}
NEW={new}
OLD={old}
STARTED={started}
BACK={back}
LOG={log}
RELAUNCH={relaunch}
say() {{ echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG"; }}
launch() {{ {launch}; }}
launch_old() {{ {launch_old}; }}
say "waiting for Cutaway ($PID) to close"
n=0
while kill -0 "$PID" 2>/dev/null; do
  sleep 0.2
  n=$((n + 1))
  if [ "$n" -gt 9000 ]; then say "Cutaway didn't close; not updating"; exit 1; fi
done
rm -rf "$OLD"
mkdir -p "$(dirname "$OLD")"
if ! mv "$ITEM" "$OLD"; then
  say "couldn't move the old version aside; not updating"
  [ "$RELAUNCH" = 1 ] && launch_old
  exit 1
fi
if ! mv "$NEW" "$ITEM"; then
  say "couldn't put the new version in place; putting the old one back"
  rm -rf "$ITEM"
  mv "$OLD" "$ITEM"
  [ "$RELAUNCH" = 1 ] && launch_old
  exit 1
fi
say "the new version is in place"
[ "$RELAUNCH" = 1 ] || exit 0
launch &
W=$!
n=0
while [ ! -f "$STARTED" ]; do
  if ! kill -0 "$W" 2>/dev/null; then
    sleep 1
    [ -f "$STARTED" ] && break
    say "the new version closed before it had started properly; going back"
    rm -rf "$ITEM"
    mv "$OLD" "$ITEM"
    : > "$BACK"
    launch_old
    exit 1
  fi
  sleep 0.5
  n=$((n + 1))
  [ "$n" -gt 240 ] && break
done
say "the new version started"
exit 0
"#,
            pid = self.pid,
            item = sh(&self.item),
            new = sh(&self.new_item),
            old = sh(&self.previous),
            started = sh(&self.started),
            back = sh(&self.rolled_back),
            log = sh(&self.log),
            launch = self.launch,
            launch_old = self.launch_old,
        )
    }

    /// Windows' helper (PowerShell 5.1). Cutaway's own files in its folder (the
    /// new version's names, and the ones the last update listed) change places
    /// with the new ones, one at a time. Nothing else in the folder is
    /// touched, so a Cutaway.exe left loose in Downloads can't take the rest
    /// of Downloads with it.
    ///
    /// Everything it moves stays on one drive (`work` is in Cutaway's own
    /// folder), so each move is a rename: it happens or it doesn't. Whatever
    /// goes wrong, or wherever it's stopped, there's a Cutaway.exe that opens,
    /// and `after_start` finishes going back if the helper couldn't.
    pub fn powershell_script(&self) -> String {
        let work_name = self.previous.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| ".update".into());
        format!(
            r#"# Cutaway's updater, written by Cutaway: it waits for Cutaway to close, puts
# the new version in place and, if asked, opens it. Safe to delete.
$ErrorActionPreference = 'Stop'
$Id = {pid}
$Dir = {item}
$Keep = {keep}
$New = {new}
$Old = {old}
$Started = {started}
$Back = {back}
$Mark = {mark}
$Log = {log}
$Relaunch = ${relaunch}
# (A log that can't be written, on a full drive say, never stops the rest.
# UTF-8: Windows PowerShell's own choice couldn't write every folder's name.)
function Say($m) {{ try {{ Add-Content -LiteralPath $Log -Encoding UTF8 -Value ("{{0}} {{1}}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $m) }} catch {{}} }}
function Again([scriptblock]$b) {{
  for ($i = 0; ; $i++) {{ try {{ & $b; return }} catch {{ if ($i -ge 20) {{ throw }}; Start-Sleep -Milliseconds 500 }} }}
}}
function Why($e) {{ $w = $e.Exception; while ($w.InnerException) {{ $w = $w.InnerException }}; $w.Message }}
$Exe = 'Cutaway.exe'
$Aside = [IO.Path]::GetDirectoryName($New)
$Work = [IO.Path]::GetDirectoryName($Log)
# Held open until this is done: a Cutaway that's opened meanwhile sees it, and
# leaves the update alone.
$Busy = $null
function Hold {{ [IO.File]::Open((Join-Path $Work 'busy'), 'OpenOrCreate', 'ReadWrite', 'None') }}
# A name nothing has yet, for something that's in the way. (No longer than the
# names the new version came with, so there's room for it.)
function Spare {{ Join-Path $Aside ('x' + [Guid]::NewGuid().ToString('N').Substring(0, 7)) }}
# A rename: it happens or it doesn't. (Move-Item, when a file in a folder is in
# use, moves the others one by one and leaves the folder in two halves.)
function Put([string]$From, [string]$To) {{
  if ([IO.Directory]::Exists($From)) {{
    [IO.Directory]::Move($From, $To)
  }} else {{
    [IO.File]::Move($From, $To)
  }}
}}
# A file takes another's place in one step (MoveFileEx, replacing).
function Over([string]$In, [string]$At) {{
  [Microsoft.VisualBasic.FileIO.FileSystem]::MoveFile($In, $At, $true)
}}
# What's at $At goes to $Out and $In takes its place, or $At stays what it was.
# (If even that's refused for a moment, the next try carries on from there.)
# What's in $Out is never deleted: it may be all there is of the old version.
function Trade([string]$In, [string]$At, [string]$Out) {{
  if (-not (Test-Path -LiteralPath $In)) {{ throw "$(Split-Path -Leaf $In) has gone from the new version: antivirus may have taken it" }}
  if ([IO.File]::Exists($In) -and [IO.File]::Exists($At)) {{
    # A file is never missing, even if the computer stops here: the old one's
    # copied out, whole, and only then replaced.
    $Copy = Spare
    try {{
      if (-not [IO.File]::Exists($Out)) {{
        [IO.File]::Copy($At, $Copy)
        $f = [IO.File]::Open($Copy, 'Open', 'ReadWrite')
        try {{ $f.Flush($true) }} finally {{ $f.Dispose() }}
        [IO.File]::Move($Copy, $Out)
      }}
      Over $In $At
      return
    }} catch {{
      # (A program that's open, or a DLL one has loaded, can't be replaced but
      # can be renamed: that's next.)
      try {{ [IO.File]::Delete($Copy) }} catch {{}}
    }}
  }}
  $Away = $Out
  if (Test-Path -LiteralPath $Out) {{ $Away = Spare }}
  if (Test-Path -LiteralPath $At) {{
    Put $At $Away
  }}
  try {{
    Put $In $At
  }} catch {{
    $e = $_
    foreach ($c in $Away, $Out) {{
      if ((Test-Path -LiteralPath $c) -and -not (Test-Path -LiteralPath $At)) {{ try {{ Put $c $At }} catch {{}} }}
    }}
    throw $e
  }}
}}
# The same file, only copied out and never replaced: nothing to put back.
function Same([string]$a, [string]$c) {{
  if (-not ([IO.File]::Exists($a) -and [IO.File]::Exists($c))) {{ return $false }}
  if ((New-Object IO.FileInfo $a).Length -ne (New-Object IO.FileInfo $c).Length) {{ return $false }}
  try {{ (Get-FileHash -LiteralPath $a).Hash -eq (Get-FileHash -LiteralPath $c).Hash }} catch {{ $false }}
}}
# Going back: only what was taken out is put back, each in place of the new
# one with its name, Cutaway.exe first. What never moved is still the old
# version's; and one that can't be put back doesn't stop the rest.
$Moving = $false
$ExeIn = $false
function Restore {{
  if (-not $Moving) {{ return }}
  foreach ($x in @(Get-ChildItem -LiteralPath $Old -Force | Sort-Object {{ $_.Name -ne $Exe }})) {{
    $Place = Join-Path $Dir $x.Name
    $Out = Spare
    if (Same $x.FullName $Place) {{ try {{ [IO.File]::Delete($x.FullName) }} catch {{}}; continue }}
    try {{
      Again {{
        if ([IO.File]::Exists($x.FullName) -and [IO.File]::Exists($Place)) {{ try {{ Over $x.FullName $Place }} catch {{}} }}
        if (Test-Path -LiteralPath $x.FullName) {{ Trade $x.FullName $Place $Out }}
      }}
    }} catch {{
      Say "couldn't put $($x.Name) back ($(Why $_))"
      if ($x.Name -eq $Exe) {{
        # The new Cutaway.exe can't be moved: its own files stay with it.
        if ($ExeIn -and [IO.File]::Exists($Place)) {{ return }}
        # There's none at all: a file that can't be moved can often be copied.
        if (-not [IO.File]::Exists($Place)) {{ try {{ [IO.File]::Copy($x.FullName, $Place) }} catch {{ Say "couldn't copy $Exe back ($(Why $_))" }} }}
      }}
    }}
  }}
  # (Both versions' files, so the next update still knows the old one's.)
  try {{ Set-Content -LiteralPath $Listed -Value @($Ours | Select-Object -Unique) -Encoding UTF8 }} catch {{}}
}}
# The old version again. (Tried a few times: antivirus may be looking at it.)
function Reopen {{
  if ($null -ne $Busy) {{ $Busy.Dispose() }}
  try {{ Again {{ {launch_old} }} }} catch {{ Say "couldn't open Cutaway again ($(Why $_))" }}
}}
# Throws if another program has a file so it can't be moved. (Moving it to its
# own name asks Windows without changing anything. 0x80070020: in use;
# 0x80070005: not allowed. Any other answer isn't about that.)
function Free([string]$f) {{
  try {{ [IO.File]::Move($f, $f) }} catch {{
    $w = $_.Exception
    while ($w.InnerException) {{ $w = $w.InnerException }}
    if (@(-2147024864, -2147024891) -contains $w.HResult) {{ throw }}
  }}
}}
function Files([string]$p) {{
  if ([IO.Directory]::Exists($p)) {{ [IO.Directory]::GetFiles($p, '*', 'AllDirectories') }} elseif ([IO.File]::Exists($p)) {{ $p }}
}}
try {{ $Busy = Hold }} catch {{}}
Say "waiting for Cutaway ($Id) to close"
try {{ Wait-Process -Id $Id -Timeout 1800 -ErrorAction SilentlyContinue }} catch {{}}
if (Get-Process -Id $Id -ErrorAction SilentlyContinue) {{ Say "Cutaway didn't close; not updating"; exit 1 }}
Start-Sleep -Milliseconds 300
try {{
  Add-Type -AssemblyName Microsoft.VisualBasic
  if ($null -eq $Busy) {{ $Busy = Again {{ Hold }} }}
  # All of the new version has to be here still: it may have waited for hours.
  $Names = @(Get-ChildItem -LiteralPath $New -Force | ForEach-Object {{ $_.Name }})
  $Unpacked = Join-Path ([IO.Path]::GetDirectoryName($Aside)) 'unpacked.txt'
  $Want = @($Exe)
  if (Test-Path -LiteralPath $Unpacked) {{ $Want += @(Get-Content -LiteralPath $Unpacked -Encoding UTF8 | Where-Object {{ $_ }}) }}
  foreach ($w in $Want) {{ if (-not [IO.File]::Exists((Join-Path $New $w))) {{ throw "$w has gone from the new version: antivirus may have taken it" }} }}
  # Only Cutaway's own files are touched: the new version's, and the ones the
  # last update put here. Anything else in the folder (if Cutaway.exe was put
  # on the Desktop, say) stays where it is.
  $Listed = Join-Path $Work 'files.txt'
  $Ours = @($Names)
  if (Test-Path -LiteralPath $Listed) {{ try {{ $Ours += @(Get-Content -LiteralPath $Listed | Where-Object {{ $_ -and $_ -notmatch '[\\/:]' -and $_ -ne '..' -and $_ -ne '.' }}) }} catch {{ Say "couldn't read the last update's list ($_)" }} }}
  $Here = @(Get-ChildItem -LiteralPath $Dir -Force | ForEach-Object {{ $_.Name }} | Where-Object {{ $_ -ne $Keep -and $Ours -contains $_ }})
  # A file another program is using is noticed here, before anything has moved.
  $All = @($Names | ForEach-Object {{ Files (Join-Path $New $_) }}) + @($Here | ForEach-Object {{ Files (Join-Path $Dir $_) }})
  foreach ($f in $All) {{ Again {{ Free $f }} }}
  if (Test-Path -LiteralPath $Old) {{ Again {{ Put $Old (Spare) }} }}
  [void][IO.Directory]::CreateDirectory($Old)
  # (From here on, what's in $Old belongs in $Dir if this is stopped.)
  [IO.File]::WriteAllText($Mark, '')
  Say "putting the new version in"
  $Moving = $true
  # Things change places one at a time, with Cutaway.exe last.
  foreach ($n in @($Names | Where-Object {{ $_ -ne $Exe }}) + @($Exe)) {{ Again {{ Trade (Join-Path $New $n) (Join-Path $Dir $n) (Join-Path $Old $n) }} }}
  $ExeIn = $true
  # (Then what the last version had and this one doesn't.)
  foreach ($n in @($Here | Where-Object {{ $Names -notcontains $_ }})) {{ Again {{ Put (Join-Path $Dir $n) (Join-Path $Old $n) }} }}
  try {{ Set-Content -LiteralPath $Listed -Value $Names -Encoding UTF8 }} catch {{ Say "couldn't note the new version's files ($(Why $_))" }}
  Say "the new version is in place"
  if (-not $Relaunch) {{
    # (Antivirus may take a moment to make up its mind about it.)
    for ($n = 0; $n -lt 10; $n++) {{
      Start-Sleep -Milliseconds 500
      if (-not [IO.File]::Exists((Join-Path $Dir $Exe))) {{ throw "$Exe has gone from the new version: antivirus may have taken it" }}
    }}
    exit 0
  }}
}} catch {{
  Say "couldn't put the new version in place ($(Why $_)); putting the old one back"
  try {{ Restore }} catch {{ Say "couldn't put everything back ($(Why $_))" }}
  if ($Relaunch) {{ Reopen }}
  exit 1
}}
$p = $null
try {{ $p = Again {{ {launch} }} }} catch {{ Say "couldn't open the new version ($(Why $_))" }}
$Limit = 240
for ($n = 0; -not (Test-Path -LiteralPath $Started); $n++) {{
  $Bad = $null
  if ($null -eq $p) {{ $Bad = "the new version didn't open" }} elseif ($p.HasExited) {{
    Start-Sleep -Seconds 1
    if (Test-Path -LiteralPath $Started) {{ break }}
    $Bad = 'the new version closed before it had started properly'
  }} elseif ($n -ge $Limit) {{
    # Two minutes and it hasn't said it's running. If its window answers it's
    # left alone (someone may be using it, or it's asking them something). If
    # there's still none that answers ten seconds later, it's stuck.
    try {{
      $p.Refresh()
      if ($p.MainWindowHandle -ne [IntPtr]::Zero -and $p.Responding) {{ Say "the new version is open, but hasn't said it started"; exit 0 }}
    }} catch {{}}
    if ($n -ge $Limit + 20) {{
      $Bad = 'the new version got stuck starting'
      try {{ $p.Kill(); [void]$p.WaitForExit(10000) }} catch {{ Say "couldn't close it ($(Why $_))" }}
    }}
  }}
  if ($Bad) {{
    Say "$Bad; going back"
    try {{ [IO.File]::WriteAllText($Back, '') }} catch {{}}
    try {{ Restore }} catch {{ Say "couldn't put everything back ($(Why $_))" }}
    Reopen
    exit 1
  }}
  Start-Sleep -Milliseconds 500
}}
Say "the new version started"
exit 0
"#,
            pid = self.pid,
            item = ps(&self.item),
            keep = ps(Path::new(&work_name)),
            new = ps(&self.new_item),
            old = ps(&self.previous),
            started = ps(&self.started),
            back = ps(&self.rolled_back),
            mark = ps(&self.moving),
            log = ps(&self.log),
            relaunch = if self.relaunch { "true" } else { "false" },
            launch = self.launch,
            launch_old = self.launch_old,
        )
    }
}

/// A path for a POSIX shell, single-quoted.
fn sh(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

/// A path for PowerShell, single-quoted.
fn ps(p: &Path) -> String {
    // PowerShell ends a single-quoted string at any of its four single-quote
    // marks (straight and curly), so each is doubled.
    let mut out = String::from("'");
    for c in p.to_string_lossy().chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A folder for one of PowerShell's settings that takes wildcards (and has no
/// literal kind): a [ in its name would match something else, or nothing.
fn no_wildcards(p: &Path) -> PathBuf {
    let name = p.to_string_lossy();
    if !name.contains(['[', ']']) {
        return p.to_path_buf();
    }
    name.chars().flat_map(|c| matches!(c, '[' | ']' | '`').then_some('`').into_iter().chain([c])).collect::<String>().into()
}

/// Hand over to the helper: it does the rest once Cutaway has closed.
pub fn schedule(me: &Install, staged: &Staged, from: &str, relaunch: bool) -> Result<()> {
    std::fs::create_dir_all(&me.work)?;
    let rec = Record { from: from.to_string(), to: staged.version.clone(), relaunch, told: false };
    std::fs::write(me.record(), serde_json::to_vec_pretty(&rec)?).context("couldn't write down the update")?;
    let _ = std::fs::remove_file(me.started(&staged.version));
    let _ = std::fs::remove_file(me.rolled_back(&staged.version));
    let _ = std::fs::remove_file(me.moving(&staged.version));
    // (Its log starts afresh, so an old line is never taken for this one's reason.)
    let _ = std::fs::rename(me.log(), me.work.join("update-before.log"));
    let swap = Swap::new(me, staged, std::process::id(), relaunch);
    match me.platform {
        Platform::Mac => {
            let script = me.work.join("install.sh");
            std::fs::write(&script, swap.shell_script())?;
            let mut c = Command::new("/bin/sh");
            c.arg(&script).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                c.process_group(0);
            }
            c.spawn().context("couldn't start the updater")?;
        }
        Platform::Windows => {
            let script = me.work.join("install.ps1");
            // With a byte-order mark, so Windows PowerShell reads any
            // non-English letters in the folder names right.
            let mut text = "\u{feff}".to_string();
            text.push_str(&swap.powershell_script());
            std::fs::write(&script, text)?;
            spawn_powershell(&script)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn spawn_powershell(script: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let exe = windows_powershell();
    let run = |flags: u32| {
        Command::new(&exe)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    // No window, its own group, and not closed along with Cutaway (when
    // Cutaway's in a job that allows leaving it).
    const NO_WINDOW: u32 = 0x0800_0000;
    const NEW_GROUP: u32 = 0x0000_0200;
    const BREAKAWAY: u32 = 0x0100_0000;
    run(NO_WINDOW | NEW_GROUP | BREAKAWAY).or_else(|_| run(NO_WINDOW | NEW_GROUP)).context("couldn't start the updater")?;
    Ok(())
}

#[cfg(not(windows))]
fn spawn_powershell(_script: &Path) -> Result<()> {
    bail!("PowerShell is for Windows")
}

/// How the last update went, found when Cutaway starts.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// This is the new version.
    Updated { from: String },
    /// The new version didn't start, so the helper put this one back.
    RolledBack { to: String },
    /// The update didn't go in (the reason is from the helper's log).
    NotInstalled { to: String, why: String },
}

/// Look at what the last update left, and tidy up.
pub fn after_start(me: &Install, current: &str) -> Option<Outcome> {
    let rec: Option<Record> = std::fs::read(me.record()).ok().and_then(|b| serde_json::from_slice(&b).ok());
    // (Cutaway was opened again before the helper had finished: it's left to
    // it, and looked at next time.)
    if rec.as_ref().is_none_or(|r| r.to != current) && me.helper_busy() {
        return None;
    }
    let Some(mut rec) = rec else {
        // Nothing waiting: unpacked updates that were never used.
        if let Ok(list) = std::fs::read_dir(&me.work) {
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if e.path().is_dir() && name != "previous" {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        return None;
    };
    if rec.to == current {
        // The record is kept until this version has run for a while (`settled`).
        return Some(Outcome::Updated { from: rec.from });
    }
    let outcome = if me.rolled_back(&rec.to).exists() {
        Outcome::RolledBack { to: rec.to.clone() }
    } else {
        // (Lossy: helpers from older versions wrote it in the PC's own alphabet.)
        let why = std::fs::read(me.log()).ok().and_then(|l| String::from_utf8_lossy(&l).lines().last().map(|l| l.splitn(3, ' ').nth(2).unwrap_or(l).to_string())).unwrap_or_else(|| "the updater didn't run".into());
        Outcome::NotInstalled { to: rec.to.clone(), why }
    };
    // The old version is back (or never left): the update is done with, once
    // all of it is in its place (if not, that's tried again at the next start).
    // The folder it was kept in stays until the next update.
    let whole = rec.from != current || !me.moving(&rec.to).exists() || put_rest_back(me, &me.staging(&rec.to));
    let told = std::mem::replace(&mut rec.told, true);
    if whole {
        let _ = std::fs::remove_file(me.record());
        let _ = std::fs::remove_file(me.moving(&rec.to));
    } else if let Ok(b) = serde_json::to_vec_pretty(&rec) {
        let _ = std::fs::write(me.record(), b);
    }
    let _ = std::fs::remove_file(me.rolled_back(&rec.to));
    let _ = std::fs::remove_dir_all(me.staging(&rec.to));
    (!told).then_some(outcome)
}

/// This is the old version, and Windows' helper was stopped half way, or
/// couldn't put something back: what's still in `previous` goes back in its
/// place, and what has its place goes to `aside`. True once it's all back.
fn put_rest_back(me: &Install, aside: &Path) -> bool {
    let _ = std::fs::create_dir_all(aside);
    let mut whole = true;
    for e in std::fs::read_dir(me.previous()).into_iter().flatten().flatten() {
        let (from, name) = (e.path(), e.file_name());
        let at = me.item.join(&name);
        // (Cutaway.exe is this one, open now: it never left.)
        if name.eq_ignore_ascii_case("Cutaway.exe") && at.exists() {
            continue;
        }
        // A file takes the other's place in one step. If that one's in use (a
        // DLL Cutaway has loaded), or it's a folder, it's moved away first.
        if (at.is_file() || !at.exists()) && std::fs::rename(&from, &at).is_ok() {
            continue;
        }
        let out = aside.join(format!("replaced-{}-{}", std::process::id(), name.to_string_lossy()));
        if std::fs::rename(&at, &out).is_ok() {
            if std::fs::rename(&from, &at).is_ok() {
                continue;
            }
            let _ = std::fs::rename(&out, &at);
        }
        crate::logging::note(&format!("update: {} isn't back in its place yet", at.display()));
        whole = false;
    }
    whole
}

/// The new version has been running a while: tell the helper (if it's
/// watching) and let go of the old version.
pub fn settled(me: &Install, current: &str) {
    let _ = std::fs::write(me.started(current), b"");
    let _ = std::fs::remove_dir_all(me.previous());
    let _ = std::fs::remove_dir_all(me.staging(current));
    let _ = std::fs::remove_file(me.moving(current));
    let _ = std::fs::remove_file(me.record());
}

// ---- the app's side: one update at a time ------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Idle,
    Downloading { got: u64, total: Option<u64> },
    /// Checking the fingerprint, unpacking, trying it.
    Preparing,
    Ready(Staged),
    Failed(String),
}

/// When a ready update goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// Not chosen yet.
    Ask,
    /// Now: Cutaway closes and opens again.
    Restart,
    /// When Cutaway is next closed.
    OnQuit,
}

struct State {
    stage: Stage,
    finish: Finish,
    cancel: Arc<AtomicBool>,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(|| Mutex::new(State { stage: Stage::Idle, finish: Finish::Ask, cancel: Arc::new(AtomicBool::new(false)) }));

pub fn stage() -> Stage {
    STATE.lock_ok().stage.clone()
}

pub fn finish() -> Finish {
    STATE.lock_ok().finish
}

/// For scripted screenshots of the update window.
pub fn show_stage(stage: Stage, finish: Finish) {
    let mut st = STATE.lock_ok();
    st.stage = stage;
    st.finish = finish;
}

pub fn choose(f: Finish) {
    STATE.lock_ok().finish = f;
}

/// Fetch and prepare `release` in the background; `then`: when it goes in
/// once ready (Ask: wait to be told).
pub fn start(release: Release, then: Finish, waker: Waker) {
    let me = match Install::this() {
        Ok(me) => me,
        Err(e) => {
            STATE.lock_ok().stage = Stage::Failed(e);
            waker();
            return;
        }
    };
    let cancel = {
        let mut st = STATE.lock_ok();
        if matches!(st.stage, Stage::Downloading { .. } | Stage::Preparing) || (matches!(st.stage, Stage::Ready(ref s) if s.version == release.version)) {
            return;
        }
        st.cancel.store(true, Ordering::Relaxed);
        st.cancel = Arc::new(AtomicBool::new(false));
        st.stage = Stage::Downloading { got: 0, total: None };
        st.finish = then;
        st.cancel.clone()
    };
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        let w = waker.clone();
        let mut last = Instant::now();
        let r = prepare(
            &release,
            &me,
            &cancel,
            &mut |got, total| {
                let mut st = STATE.lock_ok();
                if !cancel.load(Ordering::Relaxed) {
                    st.stage = Stage::Downloading { got, total };
                }
                drop(st);
                if last.elapsed() > Duration::from_millis(100) {
                    last = Instant::now();
                    w();
                }
            },
            &mut || {
                STATE.lock_ok().stage = Stage::Preparing;
                waker();
            },
        );
        let mut st = STATE.lock_ok();
        if cancel.load(Ordering::Relaxed) {
            st.stage = Stage::Idle;
            let _ = std::fs::remove_dir_all(me.staging(&release.version));
        } else {
            st.stage = match r {
                Ok(s) => Stage::Ready(s),
                Err(e) => {
                    crate::logging::note(&format!("update to {}: {e:#}", release.version));
                    Stage::Failed(format!("{e:#}"))
                }
            };
        }
        drop(st);
        waker();
    });
}

pub fn cancel() {
    let mut st = STATE.lock_ok();
    st.cancel.store(true, Ordering::Relaxed);
    if !matches!(st.stage, Stage::Ready(_)) {
        st.stage = Stage::Idle;
    }
}

/// Back to the start after a failure (to try again).
pub fn reset() {
    let mut st = STATE.lock_ok();
    if matches!(st.stage, Stage::Failed(_)) {
        st.stage = Stage::Idle;
    }
}

/// Cutaway is closing: if an update is ready and has been told when to go
/// in, hand it to the helper. Returns what went wrong, if anything.
pub fn on_exit() -> Option<String> {
    let st = STATE.lock_ok();
    let Stage::Ready(staged) = st.stage.clone() else { return None };
    if st.finish == Finish::Ask {
        return None;
    }
    let relaunch = st.finish == Finish::Restart;
    drop(st);
    let r = Install::this().map_err(|e| anyhow!(e)).and_then(|me| schedule(&me, &staged, env!("CARGO_PKG_VERSION"), relaunch));
    match r {
        Ok(()) => None,
        Err(e) => {
            crate::logging::note(&format!("update to {}: {e:#}", staged.version));
            // Said at the next start, since the window has gone by now.
            let _ = std::fs::write(missed_file(), format!("{}\n{}", staged.version, plain_reason(&format!("{e:#}"))));
            Some(format!("{e:#}"))
        }
    }
}

fn missed_file() -> PathBuf {
    crate::config::default_config_path().with_file_name("update-not-put-in.txt")
}

/// An update that couldn't be set going when Cutaway closed: (version,
/// why), once.
pub fn missed_at_exit() -> Option<(String, String)> {
    let path = missed_file();
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let (v, why) = text.split_once('\n')?;
    Some((v.trim().to_string(), why.trim().to_string()))
}

/// The updater's usual failures in plain words, with what to do (review
/// G16); anything else as it is.
pub fn plain_reason(why: &str) -> String {
    let l = why.to_lowercase();
    // ("Access to the path '…' is denied": how Windows says a folder has a file
    // in use. Cutaway's folder was tried first, so it isn't about permission.)
    if l.contains("cannot access the file") || l.contains("access to the path") || l.contains("unauthorized operation") || l.contains("being used by another process") || l.contains("resource busy") || l.contains("text file busy") {
        "another program is using Cutaway's files (OBS, Zoom or Teams can hold its virtual camera). Close them, then update again".into()
    } else if l.contains("access is denied") || l.contains("permission denied") || l.contains("operation not permitted") {
        "Cutaway wasn't allowed to replace its own files. Move it to a folder of your own (Windows), or ask an administrator (Mac), then update again".into()
    } else if l.contains("no space left") || l.contains("not enough space") || l.contains("disk full") {
        "the drive is full. Free some space, then update again".into()
    } else if l.contains("antivirus may have taken it") {
        "part of the new version has gone, so it wasn't used. Antivirus may have taken it: allow Cutaway there, then update again".into()
    } else if l.starts_with("waiting for cutaway") || l.starts_with("putting the new version in") {
        "it was stopped before it had finished (the computer may have shut down). You can update again".into()
    } else {
        why.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cutaway-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_itself() {
        let mac = Install::of(Platform::Mac, Path::new("/Applications/Cutaway.app/Contents/MacOS/Cutaway"), Path::new("/Users/me/Library/Application Support/Cutaway")).unwrap();
        assert_eq!(mac.item, Path::new("/Applications/Cutaway.app"));
        assert_eq!(mac.work, Path::new("/Users/me/Library/Application Support/Cutaway/Updates"));
        assert!(Install::of(Platform::Mac, Path::new("/Users/me/cutaway/target/release/cutaway"), Path::new("/x")).is_err(), "a build isn't the app");
        assert!(Install::of(Platform::Mac, Path::new("/Users/me/cutaway/target/dist/cutaway"), Path::new("/x")).is_err(), "a build isn't the app");
        let win = Install::of(Platform::Windows, Path::new("D:/Shows/Cutaway/Cutaway.exe"), Path::new("")).unwrap();
        assert_eq!(win.item, Path::new("D:/Shows/Cutaway"));
        assert_eq!(win.work, Path::new("D:/Shows/Cutaway/.update"));
        assert!(Install::of(Platform::Windows, Path::new("C:/src/cutaway/target/release/cutaway.exe"), Path::new("")).is_err());
        assert!(Install::of(Platform::Windows, Path::new("C:/src/cutaway/target/dist/cutaway.exe"), Path::new("")).is_err());
        assert_eq!(Platform::Mac.asset_name("0.8.0"), "Cutaway-0.8.0-macos-arm64.zip");
        assert_eq!(Platform::Windows.asset_name("0.8.0"), "Cutaway-0.8.0-windows-x64.zip");
    }

    #[test]
    fn failures_in_plain_words() {
        assert!(plain_reason("couldn't put the new version in place (The process cannot access the file because it is being used by another process.)").starts_with("another program"));
        assert!(plain_reason("couldn't put the new version in place (Access to the path 'D:\\Shows\\Cutaway\\licenses' is denied.); putting the old one back").starts_with("another program"));
        assert!(plain_reason("couldn't put the new version in place (Attempted to perform an unauthorized operation.); putting the old one back").starts_with("another program"));
        assert!(plain_reason("Access is denied. (os error 5)").contains("allowed"));
        assert!(plain_reason("couldn't put the new version in place (Cutaway.exe has gone from the new version: antivirus may have taken it); putting the old one back").contains("Antivirus may have taken it"));
        assert!(plain_reason("waiting for Cutaway (1234) to close").starts_with("it was stopped before"));
        assert!(plain_reason("putting the new version in").starts_with("it was stopped before"));
        assert_eq!(plain_reason("something else"), "something else");
    }

    #[test]
    fn reads_fingerprints() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  Cutaway-0.8.0-macos-arm64.zip\n{b} *Cutaway-0.8.0-windows-x64.zip\nnonsense\n");
        assert_eq!(expected_sum(&sums, "Cutaway-0.8.0-macos-arm64.zip"), Some(a));
        assert_eq!(expected_sum(&sums, "Cutaway-0.8.0-windows-x64.zip"), Some("b".repeat(64)));
        assert_eq!(expected_sum(&sums, "Cutaway-0.8.0-linux.zip"), None);
        let d = temp("sha");
        std::fs::write(d.join("x"), b"abc").unwrap();
        assert_eq!(sha256(&d.join("x")).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn quotes_paths_for_the_helpers() {
        assert_eq!(sh(Path::new("/Users/o'neil/x y")), r#"'/Users/o'\''neil/x y'"#);
        assert_eq!(ps(Path::new("C:\\Users\\O'Neil\\x y")), "'C:\\Users\\O''Neil\\x y'");
    }

    /// A Mac-style app folder with a file saying which version it is.
    #[cfg(unix)]
    fn fake_app(at: &Path, which: &str) {
        std::fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        std::fs::write(at.join("Contents/which"), which).unwrap();
    }

    #[cfg(unix)]
    fn which(at: &Path) -> String {
        std::fs::read_to_string(at.join("Contents/which")).unwrap_or_default()
    }

    /// The Mac's helper, run for real with sh: it waits for Cutaway to
    /// close, swaps the app, and goes back if the new one doesn't start.
    #[cfg(unix)]
    #[test]
    fn the_shell_helper_swaps_and_goes_back() {
        for starts in [true, false] {
            let d = temp(if starts { "sh-ok" } else { "sh-back" });
            let me = Install { platform: Platform::Mac, item: d.join("Applications/Cutaway.app"), work: d.join("Updates") };
            fake_app(&me.item, "old");
            let staged = Staged { version: "9.9.9".into(), new_item: me.work.join("9.9.9/new/Cutaway.app") };
            fake_app(&staged.new_item, "new");
            // Cutaway, still closing for a moment (and seen to by a parent,
            // as the real one is: an unreaped one would look alive).
            let mut cutaway = Command::new("sleep").arg("0.6").spawn().unwrap();
            let pid = cutaway.id();
            let reaper = std::thread::spawn(move || cutaway.wait());
            let mut swap = Swap::new(&me, &staged, pid, true);
            let opened = d.join("opened-old");
            // "Opening" the new version: it starts properly, or closes at once.
            swap.launch = if starts { format!("touch {}", sh(&swap.started)) } else { "true".into() };
            swap.launch_old = format!("touch {}", sh(&opened));
            let script = d.join("install.sh");
            std::fs::write(&script, swap.shell_script()).unwrap();
            let t = Instant::now();
            let status = Command::new("/bin/sh").arg(&script).status().unwrap();
            let _ = reaper.join();
            assert!(t.elapsed() >= Duration::from_millis(500), "it waited for Cutaway to close");
            let log = std::fs::read_to_string(&swap.log).unwrap_or_default();
            if starts {
                assert!(status.success(), "{log}");
                assert_eq!(which(&me.item), "new");
                assert_eq!(which(&swap.previous), "old", "the old version is kept until the new one settles");
                assert!(!opened.exists());
            } else {
                assert!(!status.success());
                assert_eq!(which(&me.item), "old", "back to the old version: {log}");
                assert!(swap.rolled_back.exists() && opened.exists());
                assert!(log.contains("going back"), "{log}");
            }
        }
    }

    /// Updating when Cutaway quits: swapped, nothing opened; the next start
    /// says so and, once settled, lets the old version go.
    #[cfg(unix)]
    #[test]
    fn installs_on_quit_and_tidies_up() {
        let d = temp("quit");
        let me = Install { platform: Platform::Mac, item: d.join("Applications/Cutaway.app"), work: d.join("Updates") };
        fake_app(&me.item, "old");
        let staged = Staged { version: "9.9.9".into(), new_item: me.work.join("9.9.9/new/Cutaway.app") };
        fake_app(&staged.new_item, "new");
        std::fs::write(me.record(), serde_json::to_vec(&Record { from: "0.7.1".into(), to: "9.9.9".into(), relaunch: false, told: false }).unwrap()).unwrap();
        let mut swap = Swap::new(&me, &staged, 999_999, false);
        swap.launch = "exit 9".into();
        swap.launch_old = "exit 9".into();
        std::fs::write(d.join("i.sh"), swap.shell_script()).unwrap();
        assert!(Command::new("/bin/sh").arg(d.join("i.sh")).status().unwrap().success());
        assert_eq!(which(&me.item), "new");
        assert_eq!(after_start(&me, "9.9.9"), Some(Outcome::Updated { from: "0.7.1".into() }));
        settled(&me, "9.9.9");
        assert!(!me.previous().exists() && !me.staging("9.9.9").exists() && !me.record().exists());
        assert_eq!(after_start(&me, "9.9.9"), None);
    }

    /// The old version came back: the next start says why.
    #[test]
    fn reports_an_update_that_did_not_go_in() {
        let d = temp("report");
        let me = Install { platform: Platform::Mac, item: d.join("Cutaway.app"), work: d.join("Updates") };
        std::fs::create_dir_all(&me.work).unwrap();
        std::fs::write(me.record(), serde_json::to_vec(&Record { from: "0.7.1".into(), to: "9.9.9".into(), relaunch: true, told: false }).unwrap()).unwrap();
        std::fs::write(me.rolled_back("9.9.9"), b"").unwrap();
        assert_eq!(after_start(&me, "0.7.1"), Some(Outcome::RolledBack { to: "9.9.9".into() }));
        assert_eq!(after_start(&me, "0.7.1"), None, "said once");
        std::fs::write(me.record(), serde_json::to_vec(&Record { from: "0.7.1".into(), to: "9.9.9".into(), relaunch: false, told: false }).unwrap()).unwrap();
        std::fs::write(me.log(), "2026-10-22 09:00:00 waiting\n2026-10-22 09:00:01 couldn't move the old version aside; not updating\n").unwrap();
        assert_eq!(after_start(&me, "0.7.1"), Some(Outcome::NotInstalled { to: "9.9.9".into(), why: "couldn't move the old version aside; not updating".into() }));
    }

    /// The log of a helper from an older version, in the PC's own alphabet
    /// (Windows-1252 here), is still read.
    #[test]
    fn a_log_that_isnt_utf8_still_says_why() {
        let d = temp("ansi-log");
        let me = Install { platform: Platform::Windows, item: d.clone(), work: d.join(".update") };
        std::fs::create_dir_all(&me.work).unwrap();
        std::fs::write(me.record(), serde_json::to_vec(&Record { from: "0.7.1".into(), to: "9.9.9".into(), relaunch: false, told: false }).unwrap()).unwrap();
        std::fs::write(me.log(), b"2026-10-22 09:00:01 couldn't move C:\\Caf\xe9\\Cutaway.exe\r\n").unwrap();
        let Some(Outcome::NotInstalled { why, .. }) = after_start(&me, "0.7.1") else { panic!() };
        assert!(why.starts_with("couldn't move C:\\Caf") && why.ends_with("\\Cutaway.exe"), "{why}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The whole preparation against a stand-in for GitHub: download,
    /// fingerprint, unpack and a first run of the "new version".
    #[cfg(unix)]
    #[test]
    fn prepares_a_release() {
        if Command::new("zip").arg("-v").output().is_err() || (cfg!(not(target_os = "macos")) && Command::new("unzip").arg("-v").output().is_err()) {
            eprintln!("skipping: no zip/unzip here");
            return;
        }
        let d = temp("prep");
        // The release's app: its program answers --version like Cutaway.
        let app = d.join("src/Cutaway.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        let prog = app.join("Contents/MacOS/Cutaway");
        std::fs::write(&prog, "#!/bin/sh\necho cutaway 9.9.9\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        let zip_name = Platform::Mac.asset_name("9.9.9");
        let zip_path = d.join(&zip_name);
        assert!(Command::new("zip").current_dir(d.join("src")).arg("-qr").arg(&zip_path).arg("Cutaway.app").status().unwrap().success());
        let zip = std::fs::read(&zip_path).unwrap();
        let good = format!("{}  {zip_name}\n", sha256(&zip_path).unwrap());
        // Releases are signed: this test signs its own with a key of its own.
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        super::super::signing::TEST_KEY.with(|k| *k.borrow_mut() = Some(super::super::signing::hex(key.verifying_key().as_bytes())));
        for (sums, ok) in [(good.clone(), true), (format!("{}  {zip_name}\n", "0".repeat(64)), false)] {
            let sig = super::super::signing::signature(&key, sums.as_bytes());
            let url = serve(vec![("/zip".into(), zip.clone()), ("/sums".into(), sums.into_bytes()), ("/sig".into(), sig.into_bytes())]);
            let release = Release {
                version: "9.9.9".into(),
                url: String::new(),
                notes: String::new(),
                assets: vec![
                    super::super::update::Asset { name: zip_name.clone(), url: format!("{url}/zip"), size: zip.len() as u64 },
                    super::super::update::Asset { name: SUMS.into(), url: format!("{url}/sums"), size: 0 },
                    super::super::update::Asset { name: super::super::signing::SIG.into(), url: format!("{url}/sig"), size: 0 },
                ],
            };
            let me = Install { platform: Platform::Mac, item: d.join("Cutaway.app"), work: d.join(if ok { "w1" } else { "w2" }) };
            let mut seen = 0;
            let r = prepare(&release, &me, &AtomicBool::new(false), &mut |got, _| seen = seen.max(got), &mut || {});
            if ok {
                let s = r.unwrap();
                assert_eq!(s.new_item, me.work.join("9.9.9/new/Cutaway.app"));
                assert!(s.new_item.join("Contents/MacOS/Cutaway").is_file());
                assert_eq!(seen, zip.len() as u64);
                assert!(!me.work.join("9.9.9").join(&zip_name).exists(), "the download is removed once unpacked");
            } else {
                let e = r.unwrap_err().to_string();
                assert!(e.contains("fingerprint"), "{e}");
                assert!(!me.work.join("9.9.9/new").exists());
            }
        }
        // A release that isn't signed isn't used.
        let url = serve(vec![("/zip".into(), zip.clone()), ("/sums".into(), good.into_bytes())]);
        let release = Release {
            version: "9.9.9".into(),
            url: String::new(),
            notes: String::new(),
            assets: vec![
                super::super::update::Asset { name: zip_name.clone(), url: format!("{url}/zip"), size: zip.len() as u64 },
                super::super::update::Asset { name: SUMS.into(), url: format!("{url}/sums"), size: 0 },
            ],
        };
        let me = Install { platform: Platform::Mac, item: d.join("Cutaway.app"), work: d.join("w4") };
        let e = prepare(&release, &me, &AtomicBool::new(false), &mut |_, _| {}, &mut || {}).unwrap_err().to_string();
        assert!(e.contains("isn't signed"), "{e}");
        assert!(!me.work.join("9.9.9/new").exists());
        // A release without fingerprints isn't used.
        let release = Release { version: "9.9.9".into(), url: String::new(), notes: String::new(), assets: vec![super::super::update::Asset { name: zip_name, url: "http://127.0.0.1:9/zip".into(), size: 1 }] };
        let me = Install { platform: Platform::Mac, item: d.join("Cutaway.app"), work: d.join("w3") };
        assert!(prepare(&release, &me, &AtomicBool::new(false), &mut |_, _| {}, &mut || {}).unwrap_err().to_string().contains("fingerprints"));
    }

    /// A tiny web server answering each path with its body.
    #[cfg(unix)]
    fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming().take(files.len()) {
                let Ok(mut s) = stream else { continue };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = files.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone()).unwrap_or_default();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(&body);
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn powershell_quotes_curly_apostrophes_too() {
        assert_eq!(ps(Path::new("C:\\Users\\O'Neil")), "'C:\\Users\\O''Neil'");
        assert_eq!(ps(Path::new("C:\\Users\\O\u{2019}Neil")), "'C:\\Users\\O\u{2019}\u{2019}Neil'");
        assert_eq!(ps(Path::new("a\u{2018}b\u{201A}c\u{201B}d")), "'a\u{2018}\u{2018}b\u{201A}\u{201A}c\u{201B}\u{201B}d'");
    }

    /// PowerShell, to run Windows' helper for real: always on Windows, and
    /// elsewhere if CUTAWAY_TEST_PWSH says where PowerShell 7 is (as root:
    /// `hold` needs it). None: nothing to run it with here.
    fn powershell(script: &Path) -> Option<Command> {
        #[cfg(windows)]
        let mut c = Command::new(windows_powershell());
        #[cfg(not(windows))]
        let mut c = Command::new(std::env::var_os("CUTAWAY_TEST_PWSH")?);
        c.args(["-NoProfile", "-NonInteractive"]).env("POWERSHELL_TELEMETRY_OPTOUT", "1");
        if cfg!(windows) {
            c.args(["-ExecutionPolicy", "Bypass"]);
        }
        c.arg("-File").arg(script);
        Some(c)
    }

    /// Something in a folder in use by another program until this is dropped:
    /// it can't be moved or deleted (nor can a folder it's in).
    struct Held {
        #[cfg(windows)]
        _file: std::fs::File,
        #[cfg(not(windows))]
        item: PathBuf,
    }

    #[cfg(windows)]
    fn hold(item: &Path) -> Held {
        use std::os::windows::fs::OpenOptionsExt;
        // (FILE_SHARE_READ only, the usual way: others may read it, so the
        // test can too, but not write, move or delete it.)
        let file = if item.is_dir() { item.join("b.txt") } else { item.to_path_buf() };
        Held { _file: std::fs::OpenOptions::new().read(true).share_mode(1).open(file).unwrap() }
    }

    #[cfg(not(windows))]
    fn hold(item: &Path) -> Held {
        assert!(Command::new("chattr").arg("+i").arg(item).status().unwrap().success());
        Held { item: item.to_path_buf() }
    }

    #[cfg(not(windows))]
    impl Drop for Held {
        fn drop(&mut self) {
            let _ = Command::new("chattr").arg("-i").arg(&self.item).status();
        }
    }

    /// A Cutaway folder for Windows (its name with a space, an apostrophe,
    /// square brackets, which PowerShell takes for a wildcard, and letters
    /// that aren't English) with a new version waiting to go in.
    struct WinApp {
        d: PathBuf,
        dir: PathBuf,
        me: Install,
        swap: Swap,
        opened: PathBuf,
    }

    /// What both versions have; the old one also has `old-only.dll`, and the
    /// new one `new-only.dll`.
    const BOTH: [&str; 6] = ["Cutaway.exe", "README.md", "onnxruntime.dll", "licenses/a.txt", "licenses/b.txt", "licenses/c.txt"];

    impl WinApp {
        fn new(name: &str) -> WinApp {
            let d = temp(name);
            let dir = d.join("Bea O'Neill\u{2019}s caf\u{e9} [\u{30ab}\u{30e1}\u{30e9}]").join("Cutaway");
            let me = Install { platform: Platform::Windows, item: dir.clone(), work: dir.join(".update") };
            let staged = Staged { version: "9.9.9".into(), new_item: me.work.join("9.9.9").join("new").join("Cutaway") };
            for (at, which) in [(&dir, "old"), (&staged.new_item, "new")] {
                std::fs::create_dir_all(at.join("licenses")).unwrap();
                for f in BOTH {
                    std::fs::write(at.join(f), which).unwrap();
                }
                std::fs::write(at.join(format!("{which}-only.dll")), which).unwrap();
            }
            std::fs::write(dir.join("my-notes.txt"), "mine").unwrap();
            std::fs::write(me.work.join("files.txt"), "Cutaway.exe\r\nREADME.md\r\nonnxruntime.dll\r\nold-only.dll\r\nlicenses\r\n..\r\n").unwrap();
            std::fs::write(me.record(), serde_json::to_vec(&Record { from: "0.7.1".into(), to: "9.9.9".into(), relaunch: true, told: false }).unwrap()).unwrap();
            // (No process has this number, so the helper starts at once.)
            let mut swap = Swap::new(&me, &staged, 999_999, true);
            let opened = d.join("opened-old");
            swap.launch_old = format!("New-Item -ItemType File -Path {} -Force | Out-Null", ps(&opened));
            WinApp { d, dir, me, swap, opened }
        }

        /// "Opening" the new version: it starts properly, or closes at once
        /// (after `first`, some script).
        fn opens(&mut self, starts: bool, first: &str) {
            let ends = if cfg!(windows) { "Start-Process -FilePath $env:ComSpec -ArgumentList '/c','exit 1' -WindowStyle Hidden -PassThru" } else { "Start-Process -FilePath 'false' -PassThru" };
            let started = if starts { format!("New-Item -ItemType File -Path {} | Out-Null; ", ps(&self.swap.started)) } else { String::new() };
            self.swap.launch = format!("& {{ {first} {started}{ends} }}");
        }

        /// The helper's script, with `before` put in front.
        fn script(&self, before: &str) -> PathBuf {
            self.changed(before, &[])
        }

        /// The same, with some of its text changed (each has to be there once).
        fn changed(&self, before: &str, changes: &[(&str, &str)]) -> PathBuf {
            let mut text = self.swap.powershell_script();
            for (from, to) in changes {
                assert_eq!(text.matches(from).count(), 1, "{from}");
                text = text.replace(from, to);
            }
            let script = self.me.work.join("install.ps1");
            std::fs::write(&script, format!("\u{feff}{before}{text}")).unwrap();
            script
        }

        /// Every one of Cutaway's files is this version's.
        fn all(&self, which: &str) -> bool {
            BOTH.iter().all(|f| self.at(f) == which)
        }

        fn at(&self, f: &str) -> String {
            std::fs::read_to_string(self.dir.join(f)).unwrap_or_else(|_| "missing".into())
        }

        fn log(&self) -> String {
            std::fs::read(&self.swap.log).map(|l| String::from_utf8_lossy(&l).into_owned()).unwrap_or_default()
        }
    }

    impl Drop for WinApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.d);
        }
    }

    /// Windows' helper, run for real: it waits for Cutaway to close, swaps
    /// its files, and goes back if the new version doesn't start.
    #[test]
    fn the_powershell_helper_swaps_and_goes_back() {
        for starts in [true, false] {
            let mut a = WinApp::new(if starts { "ps-ok" } else { "ps-back" });
            // "Cutaway" leaves a file as it closes, which has to be there by
            // the time the new version is opened. (And what the helper says
            // about a folder is kept, whatever its name's written in.)
            let closed = a.d.join("closed");
            let says = "caf\u{e9} \u{30ab}\u{30e1}\u{30e9}";
            a.opens(starts, &format!("Say '{says}'; if (-not (Test-Path -LiteralPath {})) {{ Say 'too early' }};", ps(&closed)));
            #[cfg(windows)]
            let mut cutaway = Command::new(windows_powershell()).args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!("Start-Sleep -Seconds 4; Set-Content -LiteralPath {} -Value 1", ps(&closed))).spawn().unwrap();
            #[cfg(not(windows))]
            let mut cutaway = Command::new("sh").arg("-c").arg(format!("sleep 2; touch {}", sh(&closed))).spawn().unwrap();
            a.swap.pid = cutaway.id();
            let reaper = std::thread::spawn(move || cutaway.wait());
            let Some(mut run) = powershell(&a.script("")) else { return eprintln!("skipping: no PowerShell here") };
            let status = run.status().unwrap();
            let _ = reaper.join();
            let log = a.log();
            assert!(!log.contains("too early"), "it waited for Cutaway to close: {log}");
            assert!(log.contains(says), "the log keeps any language's letters: {log}");
            if starts {
                assert!(status.success(), "{log}");
                assert!(BOTH.iter().all(|f| a.at(f) == "new") && a.at("new-only.dll") == "new", "{log}");
                assert!(a.at("old-only.dll") == "missing", "the old version's files are set aside");
                assert!(a.swap.previous.join("old-only.dll").exists() && a.swap.previous.join("Cutaway.exe").exists());
                assert!(!a.swap.previous.join("my-notes.txt").exists());
                let listed = std::fs::read_to_string(a.me.work.join("files.txt")).unwrap_or_default();
                assert!(listed.contains("Cutaway.exe") && !listed.contains("old-only.dll"), "the new version's files are noted: {listed}");
                assert_eq!(after_start(&a.me, "9.9.9"), Some(Outcome::Updated { from: "0.7.1".into() }));
            } else {
                assert!(!status.success());
                assert!(BOTH.iter().all(|f| a.at(f) == "old") && a.at("old-only.dll") == "old", "back to the old version: {log}");
                assert!(a.swap.rolled_back.exists() && a.opened.exists(), "{log}");
                assert_eq!(after_start(&a.me, "0.7.1"), Some(Outcome::RolledBack { to: "9.9.9".into() }));
            }
            assert_eq!(a.at("my-notes.txt"), "mine", "files that aren't Cutaway's are left alone");
        }
    }

    /// The helper's own way of opening Cutaway, not a stand-in for it: from a
    /// folder with [ ] in its name too. (This "Cutaway" closes at once, so
    /// both the new version and then the old one are opened.)
    #[test]
    fn the_powershell_helper_opens_cutaway_whatever_its_folder_is_called() {
        let mut a = WinApp::new("ps-open");
        let staged = Staged { version: "9.9.9".into(), new_item: a.swap.new_item.clone() };
        a.swap = Swap::new(&a.me, &staged, 999_999, true);
        for at in [&a.dir, &a.swap.new_item] {
            let exe = at.join("Cutaway.exe");
            #[cfg(windows)]
            std::fs::copy(windows_powershell().ancestors().nth(3).unwrap().join("whoami.exe"), &exe).unwrap();
            #[cfg(not(windows))]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::write(&exe, format!("#!/bin/sh\npwd >> {}\n", sh(&a.opened))).unwrap();
                std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let Some(mut run) = powershell(&a.script("")) else { return eprintln!("skipping: no PowerShell here") };
        assert!(!run.status().unwrap().success());
        let log = a.log();
        assert!(!log.contains("couldn't") && log.contains("closed before it had started"), "{log}");
        #[cfg(not(windows))]
        {
            // (Opened without waiting: the old one may still be writing.)
            let until = Instant::now() + Duration::from_secs(20);
            let ran = || std::fs::read_to_string(&a.opened).unwrap_or_default();
            while ran().lines().count() < 2 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(ran(), format!("{0}\n{0}\n", a.dir.display()), "both, from their own folder");
        }
    }

    #[test]
    fn a_folder_named_like_a_wildcard_is_only_that_folder() {
        assert_eq!(no_wildcards(Path::new("D:\\a`b (1)")), Path::new("D:\\a`b (1)"));
        assert_eq!(no_wildcards(Path::new("D:\\Shows [2`6]")), Path::new("D:\\Shows `[2``6`]"));
    }

    /// The helper's look for files in use, before it moves anything. Taken out,
    /// what follows has to cope on its own (as when a program takes hold of a
    /// file just after the look).
    const LOOK: (&str, &str) = ("  foreach ($f in $All) { Again { Free $f } }\n", "");

    /// Another program holds one of Cutaway's files the whole time, whichever
    /// one it is, and the log can't be written either: the update doesn't go
    /// in, and every old file is where it was. (`old-only.dll` goes last, so
    /// everything else has to come back.) On Windows it's noticed before
    /// anything has moved; with that look taken out, everything comes back.
    /// (Only Windows shows that a folder isn't split: here a folder with a
    /// file in use would simply move, so `hold` holds the folder itself.)
    #[test]
    fn a_held_file_never_costs_the_powershell_helper_the_app() {
        // (Elsewhere `hold` needs Linux's chattr, and there's nothing to run the helper with anyway.)
        if cfg!(not(windows)) && std::env::var_os("CUTAWAY_TEST_PWSH").is_none() {
            return eprintln!("skipping: no PowerShell here");
        }
        let one = |item: &str, new: bool, look: bool| {
            let a = WinApp::new(&format!("ps-held-{}{}{look}", if new { "new-" } else { "" }, item.replace('.', "-")));
            // (A folder where the log goes: nothing can be written to it.)
            std::fs::create_dir(&a.swap.log).unwrap();
            let held = hold(&if new { &a.swap.new_item } else { &a.dir }.join(item));
            let Some(mut run) = powershell(&a.changed("", if look { &[] } else { &[LOOK] })) else { return eprintln!("skipping: no PowerShell here") };
            let status = run.status().unwrap();
            let case = format!("{item} held (new: {new}, look: {look})");
            let left: Vec<&str> = BOTH.iter().chain(&["old-only.dll"]).copied().filter(|f| !a.dir.join(f).exists()).collect();
            drop(held);
            assert!(!status.success() && a.opened.exists(), "{case}: the old version opens again");
            assert!(left.is_empty(), "{case}: {left:?} gone");
            for f in BOTH.iter().chain(&["old-only.dll"]) {
                assert_eq!(a.at(f), "old", "{case}: {f} is back");
            }
            assert_eq!(a.swap.moving.exists(), !(look && cfg!(windows)), "{case}: noticed before anything moves");
        };
        // (All at once: each takes the ten seconds the helper goes on trying.)
        std::thread::scope(|s| {
            for look in [true, false] {
                for item in ["licenses", "README.md", "onnxruntime.dll", "Cutaway.exe", "old-only.dll"] {
                    s.spawn(move || one(item, false, look));
                }
                for item in ["licenses", "Cutaway.exe"] {
                    s.spawn(move || one(item, true, look));
                }
            }
        });
    }

    /// Another program has a file only for a moment (antivirus, looking at it):
    /// the update still goes in, whole.
    #[test]
    fn a_file_held_for_a_moment_doesnt_stop_the_powershell_helper() {
        // (Elsewhere `hold` needs Linux's chattr, and there's nothing to run the helper with anyway.)
        if cfg!(not(windows)) && std::env::var_os("CUTAWAY_TEST_PWSH").is_none() {
            return eprintln!("skipping: no PowerShell here");
        }
        let one = |item: &str, new: bool, look: bool| {
            let mut a = WinApp::new(&format!("ps-brief-{}{}{look}", if new { "new-" } else { "" }, item.replace('.', "-")));
            a.opens(true, "");
            let tried = a.d.join("tried");
            let note = format!("[IO.File]::WriteAllText({}, ''); Start-Sleep -Milliseconds 500 }} }}", ps(&tried));
            let mut changes = vec![("Start-Sleep -Milliseconds 500 } }", note.as_str())];
            if !look {
                changes.push(LOOK);
            }
            let held = hold(&if new { &a.swap.new_item } else { &a.dir }.join(item));
            let Some(mut run) = powershell(&a.changed("", &changes)) else { return eprintln!("skipping: no PowerShell here") };
            let mut run = run.spawn().unwrap();
            // Let go once the helper has been refused.
            while !tried.exists() && run.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            drop(held);
            let status = run.wait().unwrap();
            assert!(tried.exists() && status.success() && a.all("new"), "{item} (new: {new}, look: {look}): {}", a.log());
            assert_eq!(a.at("old-only.dll"), "missing");
        };
        std::thread::scope(|s| {
            for look in [true, false] {
                for (item, new) in [("licenses", false), ("licenses", true), ("Cutaway.exe", false), ("Cutaway.exe", true)] {
                    s.spawn(move || one(item, new, look));
                }
            }
        });
    }

    /// A program that's running (or a DLL one has loaded) can't be written
    /// over on Windows, but can be renamed: the update goes in all the same.
    /// (Cutaway opened again just after it closed, here.) Elsewhere the
    /// helper's writing over is made to fail instead.
    #[test]
    fn a_program_in_use_is_renamed_out_of_the_way() {
        let mut a = WinApp::new("ps-running");
        a.opens(true, "");
        #[cfg(windows)]
        let (mut running, changes) = {
            let exe = a.dir.join("Cutaway.exe");
            std::fs::copy(windows_powershell().ancestors().nth(3).unwrap().join("cmd.exe"), &exe).unwrap();
            let child = Command::new(&exe).arg("/k").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err(), "it's in use");
            (child, [])
        };
        #[cfg(not(windows))]
        let changes = [("  [Microsoft.VisualBasic.FileIO.FileSystem]::MoveFile($In, $At, $true)\n", "  throw 'in use'\n")];
        let Some(mut run) = powershell(&a.changed("", &changes)) else { return eprintln!("skipping: no PowerShell here") };
        let status = run.status().unwrap();
        let open = {
            #[cfg(windows)]
            let r = running.try_wait().unwrap().is_none();
            #[cfg(not(windows))]
            let r = true;
            r
        };
        #[cfg(windows)]
        {
            let _ = running.kill();
            let _ = running.wait();
        }
        assert!(status.success() && a.all("new") && open, "{}", a.log());
        assert!(a.swap.previous.join("Cutaway.exe").exists());
    }

    /// Antivirus takes something out of the new version: the old one stays, or
    /// comes back. Before the update goes in (when Cutaway quits, hours later:
    /// nobody's there to see), or just after.
    #[test]
    fn a_new_version_antivirus_has_been_at_never_goes_in() {
        for (case, gone) in ["Cutaway.exe", "licenses/b.txt", "after"].into_iter().enumerate() {
            let mut a = WinApp::new(&format!("ps-taken-{case}"));
            a.swap.relaunch = false;
            note_unpacked(&a.swap.new_item, &a.me.work.join("9.9.9").join("unpacked.txt")).unwrap();
            let take = format!("  Say \"the new version is in place\"; [IO.File]::Delete({})\n", ps(&a.dir.join("Cutaway.exe")));
            let script = if gone == "after" {
                a.changed("", &[("  Say \"the new version is in place\"\n", &take)])
            } else {
                std::fs::remove_file(a.swap.new_item.join(gone)).unwrap();
                a.script("")
            };
            let Some(mut run) = powershell(&script) else { return eprintln!("skipping: no PowerShell here") };
            assert!(!run.status().unwrap().success(), "{gone}");
            assert!(a.all("old") && a.at("old-only.dll") == "old", "{gone}: {}", a.log());
            assert!(!a.opened.exists(), "it was closed, and stays closed");
            assert_eq!(a.swap.moving.exists(), gone == "after", "{gone}: noticed before anything moves");
            let Some(Outcome::NotInstalled { why, .. }) = after_start(&a.me, "0.7.1") else { panic!("{gone}") };
            assert!(plain_reason(&why).contains("Antivirus"), "{why}");
        }
    }

    /// The new version closes at once, and a file in one of its folders is
    /// still in use: the folder is never left half empty, and the rest goes
    /// back. The old copy of that folder is kept, and goes back when Cutaway
    /// is next opened.
    #[test]
    fn going_back_never_leaves_half_a_folder() {
        let mut a = WinApp::new("ps-back-held");
        let folder = a.dir.join("licenses");
        let take = if cfg!(windows) { format!("$global:Held = [IO.File]::Open({}, 'Open', 'Read', 'Read');", ps(&folder.join("b.txt"))) } else { format!("chattr +i {};", ps(&folder)) };
        a.opens(false, &take);
        let Some(mut run) = powershell(&a.script("")) else { return eprintln!("skipping: no PowerShell here") };
        assert!(!run.status().unwrap().success());
        if !cfg!(windows) {
            let _ = Command::new("chattr").arg("-i").arg(&folder).status();
        }
        let log = a.log();
        for f in ["Cutaway.exe", "README.md", "onnxruntime.dll", "old-only.dll"] {
            assert_eq!(a.at(f), "old", "{f} is back: {log}");
        }
        assert!(["a", "b", "c"].iter().all(|f| a.at(&format!("licenses/{f}.txt")) == "new"), "all of one version: {log}");
        assert!(a.opened.exists());
        assert_eq!(after_start(&a.me, "0.7.1"), Some(Outcome::RolledBack { to: "9.9.9".into() }));
        assert!(a.all("old"), "the folder goes back when it can: {log}");
    }

    /// The new version closes at once but its Cutaway.exe can't be moved: it
    /// keeps the files that came with it, rather than get the old version's.
    #[test]
    fn a_new_cutaway_that_cant_be_moved_keeps_its_own_files() {
        let mut a = WinApp::new("ps-back-held-exe");
        let exe = a.dir.join("Cutaway.exe");
        let take = if cfg!(windows) { format!("$global:Held = [IO.File]::Open({}, 'Open', 'Read', 'Read');", ps(&exe)) } else { format!("chattr +i {};", ps(&exe)) };
        a.opens(false, &take);
        let Some(mut run) = powershell(&a.script("")) else { return eprintln!("skipping: no PowerShell here") };
        assert!(!run.status().unwrap().success());
        if !cfg!(windows) {
            let _ = Command::new("chattr").arg("-i").arg(&exe).status();
        }
        assert!(a.all("new") && a.opened.exists(), "{}", a.log());
        assert_eq!(after_start(&a.me, "9.9.9"), Some(Outcome::Updated { from: "0.7.1".into() }));
    }

    /// Opening Cutaway is refused for a moment (antivirus, looking at it):
    /// it's tried again, for the new version and for the old one.
    #[test]
    fn opening_cutaway_is_tried_more_than_once() {
        for starts in [true, false] {
            let mut a = WinApp::new(&format!("ps-refused-{starts}"));
            let refused = "if ($global:Tries++ -lt 2) { throw 'refused for a moment' };";
            a.opens(starts, if starts { refused } else { "" });
            if !starts {
                a.swap.launch_old = format!("{refused} {}", a.swap.launch_old);
            }
            let Some(mut run) = powershell(&a.script("")) else { return eprintln!("skipping: no PowerShell here") };
            assert_eq!(run.status().unwrap().success(), starts, "{}", a.log());
            assert!(a.all(if starts { "new" } else { "old" }), "{}", a.log());
            assert_eq!(a.opened.exists(), !starts, "{}", a.log());
        }
    }

    /// The new version opens but never gets going: it's closed and the old one
    /// comes back. If its window answers, though, it's left alone.
    #[test]
    fn a_new_version_that_gets_stuck_is_given_up() {
        for answers in [false, true] {
            let mut a = WinApp::new(&format!("ps-stuck-{answers}"));
            let closed = a.d.join("closed");
            // (Its process, or what the helper asks of one.)
            a.swap.launch = if answers {
                format!("New-Object PSObject -Property @{{ HasExited = $false; MainWindowHandle = [IntPtr]1; Responding = $true }} | Add-Member ScriptMethod Refresh {{}} -PassThru | Add-Member ScriptMethod Kill {{ [IO.File]::WriteAllText({}, '') }} -PassThru", ps(&closed))
            } else if cfg!(windows) {
                "Start-Process -FilePath $env:ComSpec -ArgumentList '/k' -WindowStyle Hidden -PassThru | ForEach-Object { $global:Stuck = $_; $_ }".into()
            } else {
                "Start-Process -FilePath 'sleep' -ArgumentList '600' -PassThru | ForEach-Object { $global:Stuck = $_; $_ }".into()
            };
            a.swap.launch_old = format!("if ($global:Stuck.HasExited) {{ [IO.File]::WriteAllText({}, '') }}; {}", ps(&closed), a.swap.launch_old);
            let Some(mut run) = powershell(&a.changed("", &[("$Limit = 240\n", "$Limit = 2\n")])) else { return eprintln!("skipping: no PowerShell here") };
            assert_eq!(run.status().unwrap().success(), answers, "{}", a.log());
            assert!(a.all(if answers { "new" } else { "old" }), "{}", a.log());
            assert_eq!((closed.exists(), a.opened.exists()), (!answers, !answers), "{}", a.log());
        }
    }

    /// A folder this account can't change: Cutaway says so before it closes,
    /// and the helper, if it came to that, changes nothing.
    #[test]
    fn a_folder_that_cant_be_changed_is_left_as_it_was() {
        if powershell(Path::new("")).is_none() {
            return eprintln!("skipping: no PowerShell here");
        }
        let a = WinApp::new("ps-no-leave");
        let script = a.script("");
        // (Nothing in it may be added, renamed or deleted; .update inside is left
        // alone, so the helper gets as far as it can.)
        #[cfg(windows)]
        let lock = |on: bool| {
            let icacls = windows_powershell().ancestors().nth(3).unwrap().join("icacls.exe");
            for (p, rights) in [(a.dir.clone(), "*S-1-1-0:(WD,AD,DC)"), (a.dir.join("Cutaway.exe"), "*S-1-1-0:(DE)"), (a.dir.join("README.md"), "*S-1-1-0:(DE)"), (a.dir.join("onnxruntime.dll"), "*S-1-1-0:(DE)")] {
                assert!(Command::new(&icacls).arg(p).args(if on { ["/deny", rights] } else { ["/remove:d", "*S-1-1-0"] }).stdout(Stdio::null()).status().unwrap().success());
            }
        };
        #[cfg(not(windows))]
        let lock = |on: bool| assert!(Command::new("chattr").arg(if on { "+i" } else { "-i" }).arg(&a.dir).status().unwrap().success());
        lock(true);
        let can = writable(&a.dir);
        let status = powershell(&script).unwrap().status().unwrap();
        lock(false);
        assert!(!can, "said before Cutaway closes");
        assert!(!status.success() && a.all("old") && a.at("old-only.dll") == "old" && a.opened.exists(), "{}", a.log());
    }

    /// Everything the helper moves stays in Cutaway's own folder, so on one
    /// drive: Windows can't rename from one drive to another.
    #[test]
    fn windows_updates_are_made_ready_beside_the_app() {
        let me = Install::of(Platform::Windows, Path::new("D:/Shows/Cutaway/Cutaway.exe"), Path::new("C:/Users/me/AppData")).unwrap();
        for p in [me.staging("9.9.9"), me.previous(), me.log(), me.moving("9.9.9")] {
            assert!(p.starts_with("D:/Shows/Cutaway/.update"), "{}", p.display());
        }
    }

    /// The helper stopped at any point, going in or going back (the computer
    /// shuts down just after Cutaway closes): there's always a Cutaway.exe,
    /// and opening it makes the folder all of one version again.
    #[test]
    fn stopped_half_way_theres_still_a_cutaway() {
        if powershell(Path::new("")).is_none() {
            return eprintln!("skipping: no PowerShell here");
        }
        // Each step of the helper's that changes something, up to one of them.
        const STEPS: [&str; 14] = ["[IO.", "[void][IO.", "[Microsoft.", "Put ", "Over ", "return", "foreach (", "$Moving = $true", "$ExeIn = $true", "try { Set-Content", "try { [IO.File]::WriteAllText", "try { Restore", "Say \"", "Reopen"];
        let next = std::sync::atomic::AtomicU32::new(0);
        let last = std::sync::atomic::AtomicU32::new(u32::MAX);
        let one = |step: u32| {
            let mut a = WinApp::new(&format!("ps-stopped-{step}"));
            a.opens(false, "");
            let text: String = a.swap.powershell_script().lines().map(|l| {
                let code = l.trim_start();
                let gap = &l[..l.len() - code.len()];
                if STEPS.iter().any(|s| code.starts_with(s)) { format!("{gap}Step; {code}\n") } else { format!("{l}\n") }
            }).collect();
            let script = a.me.work.join("install.ps1");
            std::fs::write(&script, format!("\u{feff}$global:Left = {step}\nfunction Step {{ if ($global:Left-- -le 0) {{ Stop-Process -Id $PID -Force; Start-Sleep 60 }} }}\n{text}")).unwrap();
            let _ = powershell(&script).unwrap().status().unwrap();
            let log = a.log();
            let stopped = !a.opened.exists();
            let exe = a.at("Cutaway.exe");
            assert!(exe == "old" || exe == "new", "step {step}: Cutaway.exe {exe}: {log}");
            let gone: Vec<&str> = BOTH.into_iter().filter(|f| !a.dir.join(f).exists()).collect();
            assert!(gone.iter().all(|f| f.starts_with("licenses/")), "step {step}: {gone:?} gone, and Cutaway may need them to open: {log}");
            // Whichever Cutaway it is, it's opened.
            let how = after_start(&a.me, if exe == "old" { "0.7.1" } else { "9.9.9" });
            assert!(how.is_some(), "step {step}");
            assert!(a.all(&exe), "step {step}: not all {exe}: {log}");
            if exe == "old" {
                assert_eq!(a.at("old-only.dll"), "old", "step {step}: {log}");
                assert!(!a.me.record().exists() && !a.me.staging("9.9.9").exists(), "step {step}");
            }
            assert_eq!(a.at("my-notes.txt"), "mine");
            if step % 5 == 0 {
                // The next update finds things as this one left them.
                std::fs::create_dir_all(a.swap.new_item.join("licenses")).unwrap();
                BOTH.iter().for_each(|f| std::fs::write(a.swap.new_item.join(f), "newer").unwrap());
                a.opens(true, "");
                let _ = std::fs::remove_file(&a.swap.moving);
                assert!(powershell(&a.script("")).unwrap().status().unwrap().success() && a.all("newer"), "step {step}: {}", a.log());
            }
            if !stopped {
                last.fetch_min(step, Ordering::Relaxed);
            }
        };
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| loop {
                    let step = next.fetch_add(1, Ordering::Relaxed);
                    if step > last.load(Ordering::Relaxed) {
                        break;
                    }
                    one(step);
                });
            }
        });
        let last = last.load(Ordering::Relaxed);
        assert!((30..200).contains(&last), "it was stopped at every step ({last})");
    }

    /// Cutaway opened again while the helper is still at work: it touches
    /// nothing, and says how it went at the next start. (Only Windows keeps a
    /// file to one program like this.)
    #[cfg(windows)]
    #[test]
    fn cutaway_leaves_a_helper_at_work_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        let a = WinApp::new("ps-busy");
        let busy = std::fs::OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(a.me.work.join("busy")).unwrap();
        std::fs::create_dir_all(&a.swap.previous).unwrap();
        std::fs::write(a.swap.previous.join("README.md"), "older").unwrap();
        std::fs::write(&a.swap.moving, "").unwrap();
        assert_eq!(after_start(&a.me, "0.7.1"), None);
        assert!(a.me.record().exists() && a.swap.new_item.exists() && a.at("README.md") == "old");
        drop(busy);
        assert!(matches!(after_start(&a.me, "0.7.1"), Some(Outcome::NotInstalled { .. })));
        assert_eq!(a.at("README.md"), "older");
    }

    /// Something that couldn't go back is tried again at each start, and said
    /// only once. What an older update left behind is never taken for it.
    #[test]
    fn what_couldnt_go_back_is_tried_again() {
        let a = WinApp::new("ps-rest");
        std::fs::create_dir_all(a.swap.previous.join("licenses")).unwrap();
        std::fs::write(a.swap.previous.join("licenses").join("a.txt"), "back").unwrap();
        std::fs::write(a.swap.previous.join("onnxruntime.dll"), "back").unwrap();
        std::fs::remove_file(a.dir.join("onnxruntime.dll")).unwrap();
        // (The helper never got as far as moving anything.)
        let record = std::fs::read(a.me.record()).unwrap();
        assert!(after_start(&a.me, "0.7.1").is_some());
        assert_eq!((a.at("onnxruntime.dll"), a.at("licenses/a.txt")), ("missing".into(), "old".into()));
        // It did, and another program has a file in the folder.
        std::fs::write(a.me.record(), record).unwrap();
        std::fs::write(&a.swap.moving, "").unwrap();
        if cfg!(windows) || powershell(Path::new("")).is_some() {
            let held = hold(&a.dir.join("licenses"));
            assert!(after_start(&a.me, "0.7.1").is_some());
            drop(held);
            assert_eq!((a.at("onnxruntime.dll"), a.at("licenses/a.txt"), a.at("licenses/b.txt")), ("back".into(), "old".into(), "old".into()));
            assert_eq!(after_start(&a.me, "0.7.1"), None, "said once");
        } else {
            assert!(after_start(&a.me, "0.7.1").is_some());
        }
        assert_eq!(a.at("licenses/a.txt"), "back");
        assert!(!a.me.record().exists());
        assert_eq!(after_start(&a.me, "0.7.1"), None);
    }
}
