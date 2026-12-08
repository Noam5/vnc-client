//! Installing and removing the desktop launcher. Ported from `launcher.py`.

use std::path::{Path, PathBuf};

pub const ICON_NAME: &str = "vnc-client";
pub const APP_NAME: &str = "VNC Client";
pub const ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

/// What a tool run produced: success, and its trimmed stdout plus stderr.
pub struct ToolRun {
    pub ok: bool,
    pub output: String,
}

/// Runs an external tool: `None` when it is not on PATH.
type Runner<'a> = &'a dyn Fn(&str, &[&str]) -> Option<ToolRun>;

/// Characters the freedesktop spec reserves in an Exec value.
const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";

fn quote(argument: &str) -> String {
    if !argument.chars().any(|c| RESERVED.contains(c)) {
        return argument.to_string();
    }
    let mut out = String::from("\"");
    for c in argument.chars() {
        if matches!(c, '\\' | '"' | '`' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A freedesktop desktop entry that launches `exec`.
///
/// Deliberately goes beyond launcher.py: a literal `%` in the command is
/// written `%%` (the spec's field-code escape), applied after quoting.
pub fn desktop_entry(exec: &Path) -> String {
    let lines = [
        "[Desktop Entry]".to_string(),
        "Type=Application".into(),
        "Version=1.0".into(),
        format!("Name={APP_NAME}"),
        "GenericName=Remote Desktop Viewer".into(),
        "Comment=Connect to a VNC server and control the remote desktop".into(),
        format!("Exec={}", quote(&exec.to_string_lossy()).replace('%', "%%")),
        format!("Icon={ICON_NAME}"),
        "Terminal=false".into(),
        "Categories=Network;RemoteAccess;".into(),
        "Keywords=VNC;RFB;remote;desktop;viewer;".into(),
        "StartupNotify=true".into(),
        format!("StartupWMClass={}", crate::app::WM_CLASS),
    ];
    lines.join("\n") + "\n"
}

/// Install the launcher, its icons and the binary. Returns report lines.
pub fn install(prefix: Option<PathBuf>, home: &Path, exe: &Path) -> Result<Vec<String>, String> {
    install_with(&run_tool, prefix, home, exe)
}

/// Remove everything [`install`] wrote. Returns report lines.
pub fn uninstall(prefix: Option<PathBuf>, home: &Path) -> Result<Vec<String>, String> {
    uninstall_with(&run_tool, prefix, home)
}

/// The data root: an explicit prefix, else `xdg` if it is absolute (the spec
/// says to ignore empty and relative values), else `~/.local/share`.
fn data_root(prefix: Option<PathBuf>, xdg: Option<&std::ffi::OsStr>, home: &Path) -> PathBuf {
    if let Some(p) = prefix {
        return p;
    }
    match xdg {
        Some(x) if Path::new(x).is_absolute() => PathBuf::from(x),
        _ => home.join(".local").join("share"),
    }
}

fn resolve_root(prefix: Option<PathBuf>, home: &Path) -> PathBuf {
    data_root(prefix, std::env::var_os("XDG_DATA_HOME").as_deref(), home)
}

fn entry_path(root: &Path) -> PathBuf {
    root.join("applications").join(format!("{ICON_NAME}.desktop"))
}

/// Every icon file, with its pixel size (`None` for the scalable SVG).
fn icon_paths(root: &Path) -> Vec<(PathBuf, Option<u32>)> {
    let theme = root.join("icons").join("hicolor");
    let mut paths: Vec<_> = ICON_SIZES
        .iter()
        .map(|&s| {
            let dir = format!("{s}x{s}");
            (theme.join(dir).join("apps").join(format!("{ICON_NAME}.png")), Some(s))
        })
        .collect();
    paths.push((theme.join("scalable").join("apps").join(format!("{ICON_NAME}.svg")), None));
    paths
}

fn binary_path(home: &Path) -> PathBuf {
    home.join(".local").join("bin").join(ICON_NAME)
}

/// The real command runner: `None` if the tool is not on PATH.
fn run_tool(tool: &str, args: &[&str]) -> Option<ToolRun> {
    match std::process::Command::new(tool)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            Some(ToolRun { ok: out.status.success(), output: text.trim().to_string() })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(ToolRun { ok: false, output: e.to_string() }),
    }
}

fn io_err(path: &Path, e: std::io::Error) -> String {
    format!("cannot write {}: {e}", path.display())
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    std::fs::write(path, data).map_err(|e| io_err(path, e))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| io_err(path, e))
}

/// Copy `exe` to `dest` (0755) unless they are the same file. True if copied.
fn copy_binary(exe: &Path, dest: &Path) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    if let (Ok(a), Ok(b)) = (exe.canonicalize(), dest.canonicalize()) {
        if a == b {
            return Ok(false);
        }
    }
    let dir = dest.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    // Via a temporary name, so replacing a binary that is running works.
    let temp = dir.join(format!(".{ICON_NAME}.tmp{}", std::process::id()));
    let result = std::fs::copy(exe, &temp)
        .and_then(|_| std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&temp, dest));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(io_err(dest, e));
    }
    Ok(true)
}

fn report(label: &str, outcome: Option<ToolRun>, ok: &str, missing: &str) -> String {
    let text = match outcome {
        None => missing.to_string(),
        Some(run) => {
            let head = if run.ok { ok } else { "failed" };
            if run.output.is_empty() {
                head.to_string()
            } else {
                format!("{head}: {}", run.output)
            }
        }
    };
    format!("  {label:17}: {text}")
}

fn refresh(run: Runner, root: &Path) -> Vec<String> {
    let apps = root.join("applications");
    let theme = root.join("icons").join("hicolor");
    vec![
        report(
            "desktop database",
            run("update-desktop-database", &[&apps.to_string_lossy()]),
            "refreshed",
            "tool not installed, skipped",
        ),
        report(
            "icon cache",
            run("gtk-update-icon-cache", &["-f", "-t", &theme.to_string_lossy()]),
            "refreshed",
            "tool not installed, skipped",
        ),
    ]
}

fn install_with(
    run: Runner,
    prefix: Option<PathBuf>,
    home: &Path,
    exe: &Path,
) -> Result<Vec<String>, String> {
    let root = resolve_root(prefix, home);
    let bin = binary_path(home);
    // Deliberately beyond launcher.py: a newline cannot be expressed in Exec.
    if bin.to_string_lossy().contains('\n') {
        return Err(format!("cannot install to {}: path contains a newline", bin.display()));
    }

    // Icons, then the binary, then the entry last, so the menu entry only
    // appears once everything it refers to exists.
    let icons = icon_paths(&root);
    for (path, size) in &icons {
        let data = match size {
            Some(s) => crate::ui::icons::render(&crate::ui::icons::Icon::Launcher, *s, (0, 0, 0))
                .encode_png()
                .map_err(|e| format!("cannot encode {}: {e}", path.display()))?,
            None => crate::ui::icons::launcher_svg().into_bytes(),
        };
        write_file(path, &data, 0o644)?;
    }
    let copied = copy_binary(exe, &bin)?;
    let entry = entry_path(&root);
    write_file(&entry, desktop_entry(&bin).as_bytes(), 0o644)?;

    let mut lines = vec![
        format!("Installed {APP_NAME} launcher"),
        format!("  entry            : {}", entry.display()),
        format!(
            "  icons            : {} under {}",
            icons.len(),
            root.join("icons").join("hicolor").display()
        ),
        format!(
            "  command          : {} ({})",
            bin.display(),
            if copied { "copied" } else { "already in place" }
        ),
    ];
    lines.push(report(
        "validation",
        run("desktop-file-validate", &[&entry.to_string_lossy()]),
        "ok",
        "validator not installed, skipped",
    ));
    lines.extend(refresh(run, &root));
    Ok(lines)
}

fn uninstall_with(run: Runner, prefix: Option<PathBuf>, home: &Path) -> Result<Vec<String>, String> {
    let root = resolve_root(prefix, home);
    let mut targets = vec![entry_path(&root)];
    targets.extend(icon_paths(&root).into_iter().map(|(p, _)| p));
    targets.push(binary_path(home));
    let mut removed = 0;
    for path in targets {
        if path.symlink_metadata().is_ok() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
            removed += 1;
        }
    }
    let mut lines = vec![format!("Removed {removed} file(s) from {}", root.display())];
    lines.extend(refresh(run, &root));
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn entry() -> String {
        desktop_entry(Path::new("/opt/app/vnc-client"))
    }

    fn no_tools(_: &str, _: &[&str]) -> Option<ToolRun> {
        None
    }

    fn tool(ok: bool, output: &str) -> Option<ToolRun> {
        Some(ToolRun { ok, output: output.into() })
    }

    fn tree(root: &Path) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            let Ok(rd) = fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = vec![];
        walk(root, root, &mut out);
        out.sort();
        out
    }

    /// A fake exe plus fresh home and prefix directories.
    struct Env {
        _tmp: tempdir::Dir,
        home: PathBuf,
        prefix: PathBuf,
        exe: PathBuf,
    }

    mod tempdir {
        use std::path::PathBuf;
        pub struct Dir(pub PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn env() -> Env {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir().join(format!(
            "vnc-launcher-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let home = base.join("home");
        let prefix = base.join("share");
        let src = base.join("src");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&src).unwrap();
        let exe = src.join("vnc-client");
        fs::write(&exe, b"#!/bin/sh\n").unwrap();
        Env { _tmp: tempdir::Dir(base), home, prefix, exe }
    }

    fn install_plain(e: &Env) -> Result<Vec<String>, String> {
        install_with(&no_tools, Some(e.prefix.clone()), &e.home, &e.exe)
    }

    // --- desktop entry -------------------------------------------------------

    #[test]
    fn the_entry_declares_itself_an_application() {
        let text = entry();
        assert!(text.starts_with("[Desktop Entry]"));
        assert!(text.contains("Type=Application"));
    }

    #[test]
    fn the_entry_runs_the_given_command() {
        assert!(entry().contains("Exec=/opt/app/vnc-client\n"));
    }

    #[test]
    fn the_entry_does_not_ask_for_a_terminal() {
        assert!(entry().contains("Terminal=false"));
    }

    #[test]
    fn the_icon_is_referenced_by_theme_name_not_by_path() {
        assert!(entry().contains(&format!("Icon={ICON_NAME}\n")));
        assert!(!entry().contains("Icon=/"));
    }

    #[test]
    fn the_entry_is_filed_under_network_remote_access() {
        assert!(entry().contains("Categories=Network;RemoteAccess;"));
    }

    #[test]
    fn the_entry_has_the_python_names_and_keywords() {
        let text = entry();
        assert!(text.contains("Name=VNC Client\n"));
        assert!(text.contains("GenericName=Remote Desktop Viewer\n"));
        assert!(text.contains(
            "Comment=Connect to a VNC server and control the remote desktop\n"
        ));
        assert!(text.contains("Keywords=VNC;RFB;remote;desktop;viewer;\n"));
        assert!(text.contains("StartupNotify=true\n"));
    }

    #[test]
    fn the_entry_names_the_window_class_so_the_taskbar_matches_it() {
        assert!(entry().contains(&format!("StartupWMClass={}\n", crate::app::WM_CLASS)));
    }

    #[test]
    fn a_command_path_containing_spaces_is_quoted() {
        let text = desktop_entry(Path::new("/home/a b/vnc-client"));
        assert!(text.contains("Exec=\"/home/a b/vnc-client\"\n"));
    }

    #[test]
    fn reserved_characters_in_the_command_are_escaped() {
        let text = desktop_entry(Path::new("/h/a\"b$c`d\\e/vnc-client"));
        assert!(text.contains("Exec=\"/h/a\\\"b\\$c\\`d\\\\e/vnc-client\"\n"), "{text}");
    }

    #[test]
    fn a_plain_command_is_left_unquoted() {
        assert!(desktop_entry(Path::new("/usr/bin/vnc-client"))
            .contains("Exec=/usr/bin/vnc-client\n"));
    }

    #[test]
    fn the_entry_ends_with_a_newline() {
        assert!(entry().ends_with('\n'));
    }

    #[test]
    fn the_entry_passes_the_freedesktop_validator_when_installed() {
        let e = env();
        let path = e._tmp.0.join("vnc-client.desktop");
        fs::write(&path, entry()).unwrap();
        match std::process::Command::new("desktop-file-validate").arg(&path).output() {
            Ok(out) => assert!(
                out.status.success(),
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(_) => eprintln!("desktop-file-validate not installed; skipped"),
        }
    }

    // The Python artwork tests (corners, screen colour, cursor, SVG) belong to
    // icons.rs; the virtualenv-path cases (default_command, venv symlink,
    // interpreter fallback) have no Rust counterpart, since the launcher runs
    // the installed binary directly.

    // --- install and remove --------------------------------------------------

    #[test]
    fn installing_writes_the_entry_and_every_icon_size() {
        let e = env();
        install_plain(&e).unwrap();
        let files = tree(&e.prefix);
        assert!(files.contains(&format!("applications/{ICON_NAME}.desktop")));
        for size in ICON_SIZES {
            assert!(files.contains(&format!("icons/hicolor/{size}x{size}/apps/{ICON_NAME}.png")));
        }
        assert!(files.contains(&format!("icons/hicolor/scalable/apps/{ICON_NAME}.svg")));
    }

    #[test]
    fn the_installed_pngs_decode_at_their_size_with_transparent_corners() {
        let e = env();
        install_plain(&e).unwrap();
        let p = e.prefix.join(format!("icons/hicolor/256x256/apps/{ICON_NAME}.png"));
        let pixmap = tiny_skia::Pixmap::load_png(&p).unwrap();
        assert_eq!((pixmap.width(), pixmap.height()), (256, 256));
        assert_eq!(pixmap.pixel(0, 0).unwrap().alpha(), 0);
        assert_eq!(pixmap.pixel(128, 110).unwrap().alpha(), 255);
    }

    #[test]
    fn the_installed_entry_is_readable_but_not_executable() {
        let e = env();
        install_plain(&e).unwrap();
        let p = e.prefix.join(format!("applications/{ICON_NAME}.desktop"));
        assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o644);
    }

    #[test]
    fn the_binary_is_copied_executable_and_the_entry_points_at_it() {
        let e = env();
        install_plain(&e).unwrap();
        let bin = e.home.join(".local/bin/vnc-client");
        assert_eq!(fs::read(&bin).unwrap(), fs::read(&e.exe).unwrap());
        assert_eq!(fs::metadata(&bin).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(!fs::symlink_metadata(&bin).unwrap().file_type().is_symlink());
        let text = fs::read_to_string(e.prefix.join(format!("applications/{ICON_NAME}.desktop")))
            .unwrap();
        assert!(text.contains(&format!("Exec={}\n", bin.display())), "{text}");
    }

    #[test]
    fn installing_the_binary_over_itself_is_skipped() {
        let e = env();
        install_plain(&e).unwrap();
        let bin = e.home.join(".local/bin/vnc-client");
        let lines = install_with(&no_tools, Some(e.prefix.clone()), &e.home, &bin).unwrap();
        assert_eq!(fs::read(&bin).unwrap(), fs::read(&e.exe).unwrap());
        assert!(lines.iter().any(|l| l.contains("already in place")), "{lines:?}");
    }

    #[test]
    fn installing_twice_is_harmless() {
        let e = env();
        let first = install_plain(&e).unwrap();
        let before = tree(&e.prefix);
        let second = install_plain(&e).unwrap();
        assert_eq!(first, second);
        assert_eq!(before, tree(&e.prefix));
    }

    #[test]
    fn uninstalling_removes_everything_it_installed() {
        let e = env();
        install_plain(&e).unwrap();
        uninstall_with(&no_tools, Some(e.prefix.clone()), &e.home).unwrap();
        assert_eq!(tree(&e.prefix), Vec::<String>::new());
    }

    #[test]
    fn install_then_uninstall_leaves_nothing_behind() {
        let e = env();
        install_plain(&e).unwrap();
        assert!(!tree(&e.home).is_empty());
        uninstall_with(&no_tools, Some(e.prefix.clone()), &e.home).unwrap();
        assert_eq!(tree(&e.prefix), Vec::<String>::new());
        assert_eq!(tree(&e.home), Vec::<String>::new());
    }

    #[test]
    fn uninstalling_leaves_other_peoples_files_alone() {
        let e = env();
        let stranger = e.prefix.join("applications/someone-else.desktop");
        fs::create_dir_all(stranger.parent().unwrap()).unwrap();
        fs::write(&stranger, "[Desktop Entry]\n").unwrap();
        install_plain(&e).unwrap();
        uninstall_with(&no_tools, Some(e.prefix.clone()), &e.home).unwrap();
        assert!(stranger.exists());
    }

    #[test]
    fn uninstalling_when_nothing_is_installed_is_not_an_error() {
        let e = env();
        let lines = uninstall_with(&no_tools, Some(e.prefix.clone()), &e.home).unwrap();
        assert!(lines[0].starts_with("Removed 0 file(s)"), "{lines:?}");
    }

    #[test]
    fn an_unwritable_destination_is_an_error_naming_the_path() {
        let e = env();
        // A file where the applications directory should be.
        fs::create_dir_all(&e.prefix).unwrap();
        fs::write(e.prefix.join("applications"), "x").unwrap();
        let err = install_plain(&e).unwrap_err();
        assert!(err.contains("applications"), "{err}");
    }

    // --- external tools ------------------------------------------------------

    #[test]
    fn tools_are_run_when_present_and_reported() {
        let e = env();
        let calls = RefCell::new(Vec::<String>::new());
        let runner = |name: &str, args: &[&str]| {
            calls.borrow_mut().push(format!("{name} {}", args.join(" ")));
            tool(true, "")
        };
        let lines = install_with(&runner, Some(e.prefix.clone()), &e.home, &e.exe).unwrap();
        let calls = calls.borrow();
        assert!(calls.iter().any(|c| c.starts_with("update-desktop-database ")));
        assert!(calls.iter().any(|c| c.starts_with("gtk-update-icon-cache -f -t ")));
        assert!(calls.iter().any(|c| c.starts_with("desktop-file-validate ")));
        assert!(lines.iter().any(|l| l.contains("desktop database") && l.contains("refreshed")));
        assert!(lines.iter().any(|l| l.contains("icon cache") && l.contains("refreshed")));
        assert!(lines.iter().any(|l| l.contains("validation") && l.contains("ok")));
    }

    #[test]
    fn missing_tools_are_reported_not_errors() {
        let e = env();
        let lines = install_plain(&e).unwrap();
        assert!(lines.iter().any(|l| l.ends_with("desktop database : tool not installed, skipped")));
        assert!(lines.iter().any(|l| l.ends_with("icon cache       : tool not installed, skipped")));
        assert!(lines.iter().any(|l| l.ends_with("validation       : validator not installed, skipped")));
    }

    #[test]
    fn a_failing_tool_is_reported_not_an_error() {
        let e = env();
        let runner = |_: &str, _: &[&str]| tool(false, "boom: bad cache");
        let lines = install_with(&runner, Some(e.prefix.clone()), &e.home, &e.exe).unwrap();
        assert!(lines.iter().any(|l| l.contains("icon cache") && l.ends_with("failed: boom: bad cache")));
    }

    #[test]
    fn tool_output_is_appended_to_its_report_line() {
        let e = env();
        let runner = |t: &str, _: &[&str]| {
            if t == "desktop-file-validate" { tool(true, "warning: odd") } else { tool(true, "") }
        };
        let lines = install_with(&runner, Some(e.prefix.clone()), &e.home, &e.exe).unwrap();
        assert!(lines.iter().any(|l| l.ends_with("validation       : ok: warning: odd")), "{lines:?}");
        assert!(lines.iter().any(|l| l.ends_with("icon cache       : refreshed")), "{lines:?}");
    }

    #[test]
    fn a_failed_icon_write_leaves_no_entry_and_no_binary() {
        let e = env();
        fs::create_dir_all(&e.prefix).unwrap();
        fs::write(e.prefix.join("icons"), "in the way").unwrap();
        let err = install_plain(&e).unwrap_err();
        assert!(err.contains("icons"), "{err}");
        assert!(!e.prefix.join(format!("applications/{ICON_NAME}.desktop")).exists());
        assert!(!e.home.join(".local/bin/vnc-client").exists());
    }

    #[test]
    fn a_percent_in_the_command_is_doubled() {
        let text = desktop_entry(Path::new("/h/50%/vnc-client"));
        assert!(text.contains("Exec=/h/50%%/vnc-client\n"), "{text}");
    }

    #[test]
    fn a_newline_in_the_home_path_is_refused_naming_the_path() {
        let e = env();
        let home = e.home.join("a\nb");
        let err = install_with(&no_tools, Some(e.prefix.clone()), &home, &e.exe).unwrap_err();
        assert!(err.contains("vnc-client") && err.contains("newline"), "{err}");
        assert!(tree(&e.prefix).is_empty());
    }

    #[test]
    fn the_data_root_honours_only_an_absolute_xdg_value() {
        use std::ffi::OsStr;
        let home = Path::new("/h");
        let default = PathBuf::from("/h/.local/share");
        assert_eq!(data_root(None, Some(OsStr::new("/x/data")), home), PathBuf::from("/x/data"));
        assert_eq!(data_root(None, Some(OsStr::new("")), home), default);
        assert_eq!(data_root(None, Some(OsStr::new("rel/data")), home), default);
        assert_eq!(data_root(None, None, home), default);
        assert_eq!(
            data_root(Some(PathBuf::from("/p")), Some(OsStr::new("/x")), home),
            PathBuf::from("/p")
        );
    }
}
