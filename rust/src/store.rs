//! Small on-disk memory: which certificates are trusted, and where you connect.
//!
//! Plain text in the style of ssh's known_hosts, readable and editable by hand,
//! and compatible with the files the Python client wrote. Passwords are never
//! written here, or anywhere else.
//!
//! Every read and write degrades quietly: a config directory that cannot be
//! read or written means "nothing remembered", never a failure to connect.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::protocol::pixel::DEPTHS;

const FILE_MODE: u32 = 0o600;
const PREFIX: &str = "sha256:";

/// `$XDG_CONFIG_HOME/vnc-client` when that is set and non-empty, else
/// `$HOME/.config/vnc-client`.
pub fn default_root() -> PathBuf {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    };
    base.join("vnc-client")
}

/// Lower-case hex with any colon grouping removed.
pub fn normalise_fingerprint(s: &str) -> String {
    s.replace(':', "").trim().to_lowercase()
}

/// Trusted certificate fingerprints and recently used hosts.
pub struct Store {
    root: PathBuf,
}

fn key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

/// rpartition, not partition: IPv6 literals are full of colons and the port is
/// always last.
fn split(key: &str) -> Option<(String, u16)> {
    let (host, port) = key.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((host.to_string(), port.parse().ok()?))
}

fn parse_known(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    Some((parts[0], parts[1].strip_prefix(PREFIX)?))
}

impl Store {
    pub const RECENT_LIMIT: usize = 10;

    pub fn new(root: Option<PathBuf>) -> Store {
        Store { root: root.unwrap_or_else(default_root) }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where trusted certificate fingerprints are kept.
    pub fn known_hosts_file(&self) -> PathBuf {
        self.root.join("known_hosts")
    }
    fn recent_file(&self) -> PathBuf {
        self.root.join("recent")
    }
    fn layouts_file(&self) -> PathBuf {
        self.root.join("layouts")
    }

    // --- files

    /// The file's lines; an absent file is empty. `None` means the read failed
    /// for another reason (bad UTF-8, permissions): the contents are unknown, so
    /// mutators must not rewrite the file from it.
    fn try_read_lines(&self, path: &Path) -> Option<Vec<String>> {
        match fs::read_to_string(path) {
            Ok(text) => Some(text.lines().map(str::to_string).collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
            Err(_) => None,
        }
    }

    fn write_lines(&self, path: &Path, lines: &[String]) {
        let _ = (|| -> std::io::Result<()> {
            fs::create_dir_all(&self.root)?;
            let mut file = fs::File::create(path)?;
            for line in lines {
                writeln!(file, "{line}")?;
            }
            fs::set_permissions(path, fs::Permissions::from_mode(FILE_MODE))
        })();
    }

    // --- trusted certificates

    /// The fingerprint previously trusted for this host, if any.
    /// An unreadable file means "nothing trusted"; see
    /// [`Store::try_fingerprint_for`] for when that matters.
    pub fn fingerprint_for(&self, host: &str, port: u16) -> Option<String> {
        self.try_fingerprint_for(host, port).ok().flatten()
    }

    /// [`Store::fingerprint_for`], but a file that exists and cannot be read
    /// is an error rather than "nothing trusted": a pinned certificate must
    /// never quietly turn into a first-time question. An absent file is
    /// `Ok(None)`.
    pub fn try_fingerprint_for(&self, host: &str, port: u16) -> std::io::Result<Option<String>> {
        let text = match fs::read_to_string(self.known_hosts_file()) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let k = key(host, port);
        Ok(text.lines().find_map(|line| parse_known(line).filter(|(h, _)| *h == k).map(|(_, fp)| fp.to_string())))
    }

    /// Every line except this host's, preserving comments and hand edits.
    fn without(&self, k: &str) -> Option<Vec<String>> {
        Some(
            self.try_read_lines(&self.known_hosts_file())?
                .into_iter()
                .filter(|line| parse_known(line).map_or(true, |(h, _)| h != k))
                .collect(),
        )
    }

    pub fn trust(&self, host: &str, port: u16, fingerprint: &str) {
        let k = key(host, port);
        let Some(mut lines) = self.without(&k) else { return };
        lines.push(format!("{k} {PREFIX}{}", normalise_fingerprint(fingerprint)));
        self.write_lines(&self.known_hosts_file(), &lines);
    }

    pub fn forget(&self, host: &str, port: u16) {
        let Some(lines) = self.without(&key(host, port)) else { return };
        self.write_lines(&self.known_hosts_file(), &lines);
    }

    // --- recent hosts

    /// Parsed recent lines: ((host, port), colour depth or None).
    fn recent_entries(&self) -> Vec<((String, u16), Option<u8>)> {
        self.try_recent_entries().unwrap_or_default()
    }

    fn try_recent_entries(&self) -> Option<Vec<((String, u16), Option<u8>)>> {
        let mut out: Vec<((String, u16), Option<u8>)> = Vec::new();
        for line in self.try_read_lines(&self.recent_file())? {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let Some(first) = parts.first() else { continue };
            let Some(target) = split(first) else { continue };
            if out.iter().any(|(t, _)| *t == target) {
                continue;
            }
            // Python accepts any all-digit depth; one that does not fit u8 is absent here.
            let depth = parts
                .get(1)
                .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|d| d.parse::<u8>().ok());
            out.push((target, depth));
        }
        out.truncate(Self::RECENT_LIMIT);
        Some(out)
    }

    /// Hosts most recently connected to, newest first.
    pub fn recent(&self) -> Vec<(String, u16)> {
        self.recent_entries().into_iter().map(|(t, _)| t).collect()
    }

    /// The colour depth last used with this host, if any. A depth the client
    /// cannot decode (a hand edit, say) counts as none, so no caller can
    /// select it.
    pub fn depth_for(&self, host: &str, port: u16) -> Option<u8> {
        let want = (host.to_string(), port);
        self.recent_entries()
            .into_iter()
            .find(|(t, _)| *t == want)
            .and_then(|(_, d)| d)
            .filter(|d| DEPTHS.contains(d))
    }

    /// Record a host as most recent, optionally with its colour depth.
    pub fn remember(&self, host: &str, port: u16, colours: Option<u8>) {
        let target = (host.to_string(), port);
        let Some(existing) = self.try_recent_entries() else { return };
        let mut entries = vec![(target.clone(), colours)];
        entries.extend(existing.into_iter().filter(|(t, _)| *t != target));
        entries.truncate(Self::RECENT_LIMIT);
        let lines: Vec<String> = entries
            .into_iter()
            .map(|((h, p), depth)| match depth {
                Some(d) => format!("{} {d}", key(&h, p)),
                None => key(&h, p),
            })
            .collect();
        self.write_lines(&self.recent_file(), &lines);
    }

    // --- remote desktop layouts

    fn layout_lines(&self) -> Vec<(String, String)> {
        self.try_layout_lines().unwrap_or_default()
    }

    fn try_layout_lines(&self) -> Option<Vec<(String, String)>> {
        Some(
            self.try_read_lines(&self.layouts_file())?
                .iter()
                .filter_map(|line| {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    (parts.len() == 2).then(|| (parts[0].to_string(), parts[1].to_string()))
                })
                .collect(),
        )
    }

    /// The remote desktop layout given for this host, as text, if any.
    pub fn layout_for(&self, host: &str, port: u16) -> Option<String> {
        let k = key(host, port);
        self.layout_lines().into_iter().find(|(h, _)| *h == k).map(|(_, spec)| spec)
    }

    /// Record this host's desktop layout, or forget it when `spec` is None.
    pub fn remember_layout(&self, host: &str, port: u16, spec: Option<&str>) {
        let k = key(host, port);
        let Some(existing) = self.try_layout_lines() else { return };
        let mut lines: Vec<String> = existing
            .into_iter()
            .filter(|(h, _)| *h != k)
            .map(|(h, s)| format!("{h} {s}"))
            .collect();
        if let Some(spec) = spec {
            lines.push(format!("{k} {spec}"));
        }
        self.write_lines(&self.layouts_file(), &lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir()
                .join(format!("vnc-store-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn store(&self) -> Store { Store::new(Some(self.0.clone())) }
    }
    impl Drop for Dir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn s(a: &str, p: u16) -> (String, u16) { (a.to_string(), p) }

    // --- known certificates

    #[test]
    fn unknown_host_has_no_fingerprint() {
        let d = Dir::new();
        assert_eq!(d.store().fingerprint_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn a_trusted_fingerprint_is_returned() {
        let d = Dir::new();
        let st = d.store();
        st.trust("10.0.0.5", 5900, FP_A);
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_A));
    }

    #[test]
    fn trust_survives_a_new_store_over_the_same_directory() {
        let d = Dir::new();
        d.store().trust("10.0.0.5", 5900, FP_A);
        assert_eq!(d.store().fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_A));
    }

    #[test]
    fn re_trusting_a_host_replaces_the_old_fingerprint() {
        let d = Dir::new();
        let st = d.store();
        st.trust("10.0.0.5", 5900, FP_A);
        st.trust("10.0.0.5", 5900, FP_B);
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_B));
        let text = fs::read_to_string(st.root().join("known_hosts")).unwrap();
        assert_eq!(text.matches("10.0.0.5").count(), 1);
    }

    #[test]
    fn the_same_host_on_two_ports_is_two_entries() {
        let d = Dir::new();
        let st = d.store();
        st.trust("10.0.0.5", 5900, FP_A);
        st.trust("10.0.0.5", 5901, FP_B);
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_A));
        assert_eq!(st.fingerprint_for("10.0.0.5", 5901).as_deref(), Some(FP_B));
    }

    #[test]
    fn fingerprints_are_stored_normalised() {
        let d = Dir::new();
        let st = d.store();
        let noisy: Vec<String> = (0..32).map(|i| FP_A[i * 2..i * 2 + 2].to_uppercase()).collect();
        st.trust("10.0.0.5", 5900, &noisy.join(":"));
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_A));
    }

    #[test]
    fn ipv6_hosts_round_trip_despite_their_colons() {
        let d = Dir::new();
        let st = d.store();
        st.trust("fd7a:115c::1", 5900, FP_A);
        assert_eq!(st.fingerprint_for("fd7a:115c::1", 5900).as_deref(), Some(FP_A));
    }

    #[test]
    fn forgetting_a_host_removes_it() {
        let d = Dir::new();
        let st = d.store();
        st.trust("10.0.0.5", 5900, FP_A);
        st.forget("10.0.0.5", 5900);
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn blank_and_comment_and_malformed_lines_are_ignored() {
        let d = Dir::new();
        let st = d.store();
        fs::write(
            st.root().join("known_hosts"),
            format!("# a comment\n\n   \ngarbage-with-no-fingerprint\n10.0.0.5:5900 sha256:{FP_A}\n"),
        )
        .unwrap();
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900).as_deref(), Some(FP_A));
    }

    #[test]
    fn comments_and_unparseable_lines_survive_a_rewrite() {
        let d = Dir::new();
        let st = d.store();
        fs::write(
            st.root().join("known_hosts"),
            format!("# keep me\ngarbage\n10.0.0.5:5900 sha256:{FP_A}\n"),
        )
        .unwrap();
        st.trust("10.0.0.6", 5900, FP_B);
        st.forget("10.0.0.5", 5900);
        let text = fs::read_to_string(st.root().join("known_hosts")).unwrap();
        assert_eq!(text, format!("# keep me\ngarbage\n10.0.0.6:5900 sha256:{FP_B}\n"));
    }

    #[test]
    fn known_hosts_is_not_world_readable() {
        let d = Dir::new();
        let st = d.store();
        st.trust("10.0.0.5", 5900, FP_A);
        let mode = fs::metadata(st.root().join("known_hosts")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{:o}", mode & 0o777);
    }

    #[test]
    fn files_are_mode_0600() {
        let d = Dir::new();
        let st = d.store();
        st.trust("h", 1, FP_A);
        st.remember("h", 1, Some(8));
        st.remember_layout("h", 1, Some("1x1+0+0"));
        for name in ["known_hosts", "recent", "layouts"] {
            let mode = fs::metadata(st.root().join(name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }

    #[test]
    fn try_fingerprint_for_reads_like_fingerprint_for() {
        let d = Dir::new();
        let st = d.store();
        assert_eq!(st.try_fingerprint_for("10.0.0.5", 5900).unwrap(), None);
        st.trust("10.0.0.5", 5900, FP_A);
        assert_eq!(st.try_fingerprint_for("10.0.0.5", 5900).unwrap().as_deref(), Some(FP_A));
        assert_eq!(st.try_fingerprint_for("10.0.0.5", 5901).unwrap(), None);
    }

    #[test]
    fn try_fingerprint_for_reports_an_unreadable_file() {
        let d = Dir::new();
        let st = d.store();
        // Invalid UTF-8 around a valid line: the trust in it cannot be known.
        let mut bytes = b"10.0.0.5:5900 sha256:".to_vec();
        bytes.extend_from_slice(FP_A.as_bytes());
        bytes.extend_from_slice(b"\n\xff\xfe\n");
        fs::write(st.known_hosts_file(), bytes).unwrap();
        let err = st.try_fingerprint_for("10.0.0.5", 5900).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        // The forgiving query still answers "nothing".
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900), None);
        // A directory in its place is unreadable too.
        fs::remove_file(st.known_hosts_file()).unwrap();
        fs::create_dir(st.known_hosts_file()).unwrap();
        assert!(st.try_fingerprint_for("10.0.0.5", 5900).is_err());
    }

    // --- recent hosts

    #[test]
    fn no_recent_hosts_initially() {
        let d = Dir::new();
        assert!(d.store().recent().is_empty());
    }

    #[test]
    fn remembered_host_comes_back() {
        let d = Dir::new();
        let st = d.store();
        st.remember("10.0.0.5", 5900, None);
        assert_eq!(st.recent(), vec![s("10.0.0.5", 5900)]);
    }

    #[test]
    fn most_recent_host_is_first() {
        let d = Dir::new();
        let st = d.store();
        st.remember("a", 5900, None);
        st.remember("b", 5901, None);
        assert_eq!(st.recent(), vec![s("b", 5901), s("a", 5900)]);
    }

    #[test]
    fn re_remembering_moves_a_host_to_the_front_without_duplicating() {
        let d = Dir::new();
        let st = d.store();
        st.remember("a", 5900, None);
        st.remember("b", 5900, None);
        st.remember("a", 5900, None);
        assert_eq!(st.recent(), vec![s("a", 5900), s("b", 5900)]);
    }

    #[test]
    fn recent_list_is_capped() {
        let d = Dir::new();
        let st = d.store();
        for n in 0..Store::RECENT_LIMIT + 5 {
            st.remember(&format!("host{n}"), 5900, None);
        }
        let recent = st.recent();
        assert_eq!(recent.len(), Store::RECENT_LIMIT);
        assert_eq!(recent[0], s(&format!("host{}", Store::RECENT_LIMIT + 4), 5900));
    }

    #[test]
    fn recent_ipv6_hosts_round_trip() {
        let d = Dir::new();
        let st = d.store();
        st.remember("fd7a:115c::1", 5901, None);
        assert_eq!(st.recent(), vec![s("fd7a:115c::1", 5901)]);
    }

    #[test]
    fn unreadable_config_directory_is_not_fatal() {
        let d = Dir::new();
        let blocked = d.0.join("file-where-a-dir-should-be");
        fs::write(&blocked, "not a directory").unwrap();
        let st = Store::new(Some(blocked));
        assert!(st.recent().is_empty());
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900), None);
        st.trust("10.0.0.5", 5900, FP_A);
        st.remember("10.0.0.5", 5900, None);
        st.remember_layout("10.0.0.5", 5900, Some("x"));
        st.forget("10.0.0.5", 5900);
    }

    // --- colour depth

    #[test]
    fn a_host_with_no_remembered_depth_reports_none() {
        let d = Dir::new();
        let st = d.store();
        st.remember("10.0.0.5", 5900, None);
        assert_eq!(st.depth_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn a_remembered_depth_comes_back() {
        let d = Dir::new();
        let st = d.store();
        st.remember("10.0.0.5", 5900, Some(16));
        assert_eq!(st.depth_for("10.0.0.5", 5900), Some(16));
    }

    #[test]
    fn the_depth_is_per_host() {
        let d = Dir::new();
        let st = d.store();
        st.remember("slow", 5900, Some(8));
        st.remember("fast", 5900, Some(32));
        assert_eq!(st.depth_for("slow", 5900), Some(8));
        assert_eq!(st.depth_for("fast", 5900), Some(32));
    }

    #[test]
    fn re_remembering_updates_the_depth() {
        let d = Dir::new();
        let st = d.store();
        st.remember("10.0.0.5", 5900, Some(8));
        st.remember("10.0.0.5", 5900, Some(16));
        assert_eq!(st.depth_for("10.0.0.5", 5900), Some(16));
    }

    #[test]
    fn a_depth_survives_a_new_store() {
        let d = Dir::new();
        d.store().remember("10.0.0.5", 5901, Some(8));
        assert_eq!(d.store().depth_for("10.0.0.5", 5901), Some(8));
    }

    #[test]
    fn remembering_a_depth_does_not_disturb_the_recent_list() {
        let d = Dir::new();
        let st = d.store();
        st.remember("a", 5900, Some(16));
        st.remember("b", 5901, None);
        assert_eq!(st.recent(), vec![s("b", 5901), s("a", 5900)]);
    }

    #[test]
    fn old_recent_lines_without_a_depth_still_load() {
        let d = Dir::new();
        let st = d.store();
        fs::write(st.root().join("recent"), "10.0.0.5:5900\n10.0.0.9:5901 8\n").unwrap();
        assert_eq!(st.recent(), vec![s("10.0.0.5", 5900), s("10.0.0.9", 5901)]);
        assert_eq!(st.depth_for("10.0.0.5", 5900), None);
        assert_eq!(st.depth_for("10.0.0.9", 5901), Some(8));
    }

    #[test]
    fn a_corrupt_depth_is_ignored_rather_than_crashing() {
        let d = Dir::new();
        let st = d.store();
        fs::write(st.root().join("recent"), "10.0.0.5:5900 banana\n").unwrap();
        assert_eq!(st.recent(), vec![s("10.0.0.5", 5900)]);
        assert_eq!(st.depth_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn a_depth_that_does_not_fit_u8_is_ignored() {
        let d = Dir::new();
        let st = d.store();
        fs::write(st.root().join("recent"), "h:1 99999\nh2:2 255\n").unwrap();
        assert_eq!(st.depth_for("h", 1), None);
        assert_eq!(st.depth_for("h2", 2), None);
    }

    #[test]
    fn a_depth_the_client_cannot_decode_is_treated_as_absent() {
        let d = Dir::new();
        let st = d.store();
        fs::write(st.root().join("recent"), "a:1 24\nb:2 0\nc:3 16\nd:4 8\ne:5 32\n").unwrap();
        assert_eq!(st.depth_for("a", 1), None);
        assert_eq!(st.depth_for("b", 2), None);
        assert_eq!(st.depth_for("c", 3), Some(16));
        assert_eq!(st.depth_for("d", 4), Some(8));
        assert_eq!(st.depth_for("e", 5), Some(32));
        // The host is still remembered.
        assert_eq!(st.recent()[0], s("a", 1));
    }

    // --- layouts

    #[test]
    fn a_host_with_no_layout_reports_none() {
        let d = Dir::new();
        assert_eq!(d.store().layout_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn a_remembered_layout_comes_back_per_host() {
        let d = Dir::new();
        let st = d.store();
        st.remember_layout("10.0.0.5", 5900, Some("3840x1080+0+0"));
        assert_eq!(st.layout_for("10.0.0.5", 5900).as_deref(), Some("3840x1080+0+0"));
        assert_eq!(st.layout_for("10.0.0.5", 5901), None);
    }

    #[test]
    fn a_layout_survives_a_new_store() {
        let d = Dir::new();
        d.store().remember_layout("h", 5900, Some("3840x1080+0+0"));
        assert_eq!(d.store().layout_for("h", 5900).as_deref(), Some("3840x1080+0+0"));
    }

    #[test]
    fn re_remembering_a_layout_replaces_it() {
        let d = Dir::new();
        let st = d.store();
        st.remember_layout("h", 5900, Some("3840x1080+0+0"));
        st.remember_layout("h", 5900, Some("3840x1200+1920+0"));
        assert_eq!(st.layout_for("h", 5900).as_deref(), Some("3840x1200+1920+0"));
        let text = fs::read_to_string(st.root().join("layouts")).unwrap();
        assert_eq!(text.lines().count(), 1);
    }

    #[test]
    fn forgetting_a_layout_removes_only_that_host() {
        let d = Dir::new();
        let st = d.store();
        st.remember_layout("a", 5900, Some("3840x1080+0+0"));
        st.remember_layout("b", 5900, Some("3840x1080+0+0"));
        st.remember_layout("a", 5900, None);
        assert_eq!(st.layout_for("a", 5900), None);
        assert_eq!(st.layout_for("b", 5900).as_deref(), Some("3840x1080+0+0"));
    }

    #[test]
    fn layouts_for_ipv6_hosts_round_trip() {
        let d = Dir::new();
        let st = d.store();
        st.remember_layout("fd7a:115c::1", 5900, Some("3840x1080+0+0"));
        assert_eq!(st.layout_for("fd7a:115c::1", 5900).as_deref(), Some("3840x1080+0+0"));
    }

    // --- misc

    #[test]
    fn reads_files_written_by_the_python_client() {
        let d = Dir::new();
        let st = d.store();
        let fp = "0123456789abcdef".repeat(4);
        fs::write(st.root().join("known_hosts"), format!("# comment\n10.0.0.5:5900 sha256:{fp}\n")).unwrap();
        fs::write(st.root().join("recent"), "10.0.0.5:5900 16\nfd7a::1:5901\n").unwrap();
        fs::write(st.root().join("layouts"), "10.0.0.5:5900 left\n").unwrap();
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900), Some(fp));
        assert_eq!(st.depth_for("10.0.0.5", 5900), Some(16));
        assert_eq!(st.recent()[1], s("fd7a::1", 5901));
        assert_eq!(st.layout_for("10.0.0.5", 5900).as_deref(), Some("left"));
    }

    fn invalid_utf8_file(d: &Dir, name: &str, head: &[u8], tail: &[u8]) -> Vec<u8> {
        let mut bytes = head.to_vec();
        bytes.extend_from_slice(b"\xff\xfe");
        bytes.extend_from_slice(tail);
        fs::write(d.0.join(name), &bytes).unwrap();
        bytes
    }

    #[test]
    fn an_unreadable_known_hosts_is_never_rewritten() {
        let d = Dir::new();
        let st = d.store();
        let orig = invalid_utf8_file(
            &d,
            "known_hosts",
            b"# note ",
            format!("\n10.0.0.5:5900 sha256:{FP_A}\n").as_bytes(),
        );
        st.trust("10.0.0.6", 5900, FP_B);
        assert_eq!(fs::read(d.0.join("known_hosts")).unwrap(), orig);
        st.forget("10.0.0.5", 5900);
        assert_eq!(fs::read(d.0.join("known_hosts")).unwrap(), orig);
        assert_eq!(st.fingerprint_for("10.0.0.5", 5900), None);
    }

    #[test]
    fn an_unreadable_recent_and_layouts_are_never_rewritten() {
        let d = Dir::new();
        let st = d.store();
        let r = invalid_utf8_file(&d, "recent", b"", b"\na:1 8\n");
        let l = invalid_utf8_file(&d, "layouts", b"", b"\na:1 left\n");
        st.remember("b", 2, Some(16));
        st.remember_layout("b", 2, Some("right"));
        st.remember_layout("a", 1, None);
        assert_eq!(fs::read(d.0.join("recent")).unwrap(), r);
        assert_eq!(fs::read(d.0.join("layouts")).unwrap(), l);
    }

    #[test]
    fn default_root_ends_in_vnc_client() {
        assert!(default_root().ends_with("vnc-client"));
    }
}
