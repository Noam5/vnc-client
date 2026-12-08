//! The command line: arguments, target parsing, where the password comes
//! from, and the one-line explanations of a failed connection. The
//! equivalent of `build_parser`, `split_target`, `resolve_password` and
//! `describe_error` in `vnc_client.py`.

use std::path::PathBuf;

use clap::{ArgGroup, Parser};

use crate::error::ClientError;
use crate::protocol::ProtocolError;
use crate::session::py_repr;
use crate::ui::geometry::parse_screen;

pub const DEFAULT_PORT: u16 = 5900;

/// The environment variable a password may come from.
pub const PASSWORD_VAR: &str = "VNC_PASSWORD";

const TLS_HEADING: &str = "TLS (used when the server offers VeNCrypt)";
const LAUNCHER_HEADING: &str = "Desktop launcher";

/// `Debug` never shows the password.
#[derive(Parser, Clone)]
#[command(
    name = "vnc-client",
    version,
    about = "Connect to a VNC server and show the remote desktop.",
    after_help = "With no host, or with no password available, a connection dialog opens. Passing both a \
                  host and a password (flag or $VNC_PASSWORD) connects directly, for scripting.",
    group(ArgGroup::new("launcher").args(["install", "uninstall"]))
)]
pub struct Args {
    /// server address; host, host:port, or host::display
    pub host: Option<String>,

    /// port (default 5900)
    #[arg(short, long)]
    pub port: Option<u16>,

    /// visible to other users via ps; prefer $VNC_PASSWORD or the dialog
    #[arg(long)]
    pub password: Option<String>,

    /// trust only this certificate, as a SHA-256 hex digest
    #[arg(long, value_name = "SHA256", help_heading = TLS_HEADING)]
    pub tls_fingerprint: Option<String>,

    /// validate the certificate against this CA
    #[arg(long, value_name = "FILE", help_heading = TLS_HEADING)]
    pub tls_ca: Option<PathBuf>,

    /// encrypt but do not verify the certificate at all
    #[arg(long, help_heading = TLS_HEADING)]
    pub tls_insecure: bool,

    /// bits per pixel: 32 (default), 16 or 8. Lower depths cut bandwidth
    /// sharply at the cost of banding
    #[arg(
        long = "colours",
        visible_alias = "colors",
        value_name = "BITS",
        default_value_t = 32,
        hide_default_value = true,
        value_parser = colours_arg
    )]
    pub colours: u8,

    /// which screen a multi-monitor remote streams, for a krfb that moves the
    /// pointer too far: single (default), left or right of two matching
    /// screens, or the whole desktop as WxH+X+Y with the streamed screen's
    /// position. Remembered per host
    #[arg(long, value_name = "SCREEN", value_parser = screen_arg)]
    pub remote_screen: Option<String>,

    /// install a desktop launcher and icon for this VNC client
    #[arg(long, help_heading = LAUNCHER_HEADING)]
    pub install: bool,

    /// remove the launcher and icons
    #[arg(long, help_heading = LAUNCHER_HEADING)]
    pub uninstall: bool,

    /// data directory (default: $XDG_DATA_HOME, else ~/.local/share)
    #[arg(long, value_name = "DIR", requires = "launcher", help_heading = LAUNCHER_HEADING)]
    pub prefix: Option<PathBuf>,
}

impl std::fmt::Debug for Args {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Args")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("tls_fingerprint", &self.tls_fingerprint)
            .field("tls_ca", &self.tls_ca)
            .field("tls_insecure", &self.tls_insecure)
            .field("colours", &self.colours)
            .field("remote_screen", &self.remote_screen)
            .field("install", &self.install)
            .field("uninstall", &self.uninstall)
            .field("prefix", &self.prefix)
            .finish()
    }
}

/// The depths the client can decode.
pub const DEPTHS: [u8; 3] = [32, 16, 8];

fn colours_arg(spec: &str) -> Result<u8, String> {
    spec.parse::<u8>()
        .ok()
        .filter(|bits| DEPTHS.contains(bits))
        .ok_or_else(|| format!("invalid choice: {spec} (choose from 32, 16, 8)"))
}

fn screen_arg(spec: &str) -> Result<String, String> {
    parse_screen(spec)
}

fn parse_port(spec: &str, original: &str) -> Result<u32, String> {
    if spec.is_empty() || !spec.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid port in {}", py_repr(original)));
    }
    match spec.parse::<u32>() {
        Ok(port) if (1..=65535).contains(&port) => Ok(port),
        _ => Err(format!("port out of range in {}", py_repr(original))),
    }
}

/// Resolve a target into (host, port).
///
/// Accepts a bare host, `host:port`, the `host::display` shorthand where
/// display is an offset from 5900, and a bracketed IPv6 literal. Brackets are
/// required for IPv6, since a bare `fd7a::1` is indistinguishable from the
/// display shorthand. An explicit `port` wins over one in the target.
pub fn split_target(host: &str, port: Option<u16>) -> Result<(String, u16), String> {
    let out_of_range = || format!("port out of range in {}", py_repr(host));
    let (target, parsed) = if let Some(inner) = host.strip_prefix('[') {
        let Some(end) = inner.find(']') else {
            return Err(format!("unterminated IPv6 literal: {}", py_repr(host)));
        };
        let (target, rest) = (&inner[..end], &inner[end + 1..]);
        if let Some(spec) = rest.strip_prefix(':') {
            (target, Some(parse_port(spec, host)?))
        } else if !rest.is_empty() {
            return Err(format!("trailing junk after IPv6 literal: {}", py_repr(host)));
        } else {
            (target, None)
        }
    } else if let Some((target, display)) = host.split_once("::") {
        // Python would go on to try a port past 65535 here; that cannot be
        // connected to, so it is reported now instead.
        (target, Some(u32::from(DEFAULT_PORT) + parse_port(display, host)?))
    } else if let Some((target, spec)) = host.rsplit_once(':') {
        (target, Some(parse_port(spec, host)?))
    } else {
        (host, None)
    };
    if let Some(port) = port {
        return Ok((target.to_string(), port));
    }
    let port = match parsed {
        Some(p) => u16::try_from(p).map_err(|_| out_of_range())?,
        None => DEFAULT_PORT,
    };
    Ok((target.to_string(), port))
}

/// Password from the flag, then a non-empty `$VNC_PASSWORD`, else none.
///
/// There is no terminal prompt: with neither, the connection dialog asks,
/// and a blank answer there means no password rather than an empty one, so
/// servers offering auth type None still work.
pub fn resolve_password(explicit: Option<String>, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    explicit.or_else(|| env(PASSWORD_VAR).filter(|p| !p.is_empty()))
}

/// A one-line explanation for the failures a user can actually cause.
pub fn describe_error(e: &ClientError, host: &str, port: u16) -> String {
    let target = format!("{host}:{port}");
    match e {
        // A server's reason, when it gave one, is in the session log
        // (`App::attempt_with_prompt` writes it there).
        ClientError::AuthRejected(_) => format!("Authentication rejected by {target}: check the password."),
        ClientError::Refused => format!("Connection refused by {target}: is a VNC server listening?"),
        // A bounded wait fails with an explanation; keep it rather than
        // replacing it with something vaguer.
        ClientError::Timeout(detail) if detail.is_empty() => format!("Connection to {target} timed out."),
        ClientError::Timeout(detail) => format!("{target}: {detail}"),
        ClientError::TlsTrust(text) => format!("TLS to {target} not established: {text}"),
        ClientError::Unsupported(text) => format!("Cannot authenticate to {target}: {text}"),
        ClientError::NotVnc => {
            format!("{target} answered, but not with the RFB protocol (VNC is usually on 5900).")
        }
        ClientError::PasswordRequired => format!("{target} requires a password, and none was given."),
        ClientError::Protocol(ProtocolError::UnknownEncoding(encoding)) => format!(
            "{target} sent framebuffer encoding {encoding}, which this client cannot decode (it handles Raw, \
             ZLib and CopyRect)."
        ),
        other => format!("Could not connect to {target}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::ui::dialogs::ConnectDialog;
    use crate::ui::geometry::LEFT;
    use clap::CommandFactory;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn env_with(value: &'static str) -> impl Fn(&str) -> Option<String> {
        move |name| (name == PASSWORD_VAR).then(|| value.to_string())
    }

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("vnc-client").chain(args.iter().copied()))
    }

    fn t(host: &str, port: u16) -> Result<(String, u16), String> {
        Ok((host.to_string(), port))
    }

    #[test]
    fn debug_output_never_shows_the_password() {
        let args = parse(&["10.0.0.5", "--password", "hunter2-secret", "--tls-insecure"]).unwrap();
        let text = format!("{args:?}");
        assert!(!text.contains("hunter2-secret"), "{text}");
        assert!(text.contains("<redacted>") && text.contains("10.0.0.5") && text.contains("tls_insecure: true"), "{text}");
        let none = format!("{:?}", parse(&["10.0.0.5"]).unwrap());
        assert!(none.contains("password: None"), "{none}");
    }

    // --- target parsing (tests/test_cli.py)

    #[test]
    fn bare_host_gets_the_default_vnc_port() {
        assert_eq!(split_target("10.0.0.5", None), t("10.0.0.5", 5900));
    }

    #[test]
    fn port_can_be_appended_to_the_host() {
        assert_eq!(split_target("10.0.0.5:5901", None), t("10.0.0.5", 5901));
    }

    #[test]
    fn explicit_port_flag_wins_over_the_default() {
        assert_eq!(split_target("10.0.0.5", Some(5902)), t("10.0.0.5", 5902));
    }

    #[test]
    fn explicit_port_flag_overrides_a_port_in_the_host() {
        assert_eq!(split_target("10.0.0.5:5901", Some(5902)), t("10.0.0.5", 5902));
    }

    #[test]
    fn display_number_shorthand_is_offset_from_5900() {
        // ":1" is the conventional way to name the second display.
        assert_eq!(split_target("10.0.0.5::1", None), t("10.0.0.5", 5901));
    }

    #[test]
    fn bracketed_ipv6_literal_keeps_its_colons() {
        assert_eq!(split_target("[fd7a:115c::1]", None), t("fd7a:115c::1", 5900));
    }

    #[test]
    fn bracketed_ipv6_literal_with_a_port() {
        assert_eq!(split_target("[fd7a:115c::1]:5901", None), t("fd7a:115c::1", 5901));
    }

    #[test]
    fn non_numeric_suffix_is_not_mistaken_for_a_port() {
        assert_eq!(split_target("10.0.0.5:vnc", None), Err("invalid port in '10.0.0.5:vnc'".to_string()));
    }

    #[test]
    fn target_errors_match_python() {
        // Messages produced by vnc_client.split_target for the same inputs.
        let cases = [
            ("10.0.0.5:0", "port out of range in '10.0.0.5:0'"),
            ("10.0.0.5:65536", "port out of range in '10.0.0.5:65536'"),
            ("10.0.0.5:", "invalid port in '10.0.0.5:'"),
            ("10.0.0.5::x", "invalid port in '10.0.0.5::x'"),
            ("10.0.0.5::65000", "port out of range in '10.0.0.5::65000'"),
            ("[fd7a::1", "unterminated IPv6 literal: '[fd7a::1'"),
            ("[fd7a::1]x", "trailing junk after IPv6 literal: '[fd7a::1]x'"),
            ("[fd7a::1]:+1", "invalid port in '[fd7a::1]:+1'"),
        ];
        for (input, message) in cases {
            assert_eq!(split_target(input, None), Err(message.to_string()), "{input}");
        }
        // An explicit port still requires the target itself to parse.
        assert!(split_target("10.0.0.5:vnc", Some(5900)).is_err());
    }

    #[test]
    fn display_numbers_past_the_last_port_are_out_of_range() {
        // Python returned 70900 here and failed later, when connecting.
        assert_eq!(split_target("h::65000", None), Err("port out of range in 'h::65000'".to_string()));
        assert_eq!(split_target("h::100", None), t("h", 6000));
        assert_eq!(split_target("h::59635", None), t("h", 65535));
        assert_eq!(split_target("h::59636", None), Err("port out of range in 'h::59636'".to_string()));
    }

    // --- password resolution

    #[test]
    fn explicit_password_is_used_as_given() {
        assert_eq!(resolve_password(Some("hunter2".into()), &no_env).as_deref(), Some("hunter2"));
    }

    #[test]
    fn environment_password_is_used_when_no_flag_given() {
        assert_eq!(resolve_password(None, &env_with("fromenv")).as_deref(), Some("fromenv"));
    }

    #[test]
    fn flag_takes_precedence_over_the_environment() {
        assert_eq!(resolve_password(Some("flag".into()), &env_with("fromenv")).as_deref(), Some("flag"));
    }

    #[test]
    fn falls_back_to_prompting() {
        // There is no terminal prompt: with no flag and no environment the
        // answer is "none yet", and the connection dialog asks instead.
        assert_eq!(resolve_password(None, &no_env), None);
        assert_eq!(resolve_password(None, &env_with("")), None);
    }

    #[test]
    fn blank_prompt_means_no_password_rather_than_an_empty_one() {
        // Servers offering auth type None must not be sent an empty password.
        // The prompt is the dialog's password field.
        let dir = std::env::temp_dir().join(format!("vnc-cli-test-{}", std::process::id()));
        let store = Store::new(Some(dir.clone()));
        let dialog = ConnectDialog::new(&store, "10.0.0.5".into(), 5900, String::new(), None);
        assert_eq!(dialog.credentials().2, None);
        let dialog = ConnectDialog::new(&store, "10.0.0.5".into(), 5900, "typed".into(), None);
        assert_eq!(dialog.credentials().2.as_deref(), Some("typed"));
        let _ = std::fs::remove_dir_all(dir);
    }

    // --- colour depth

    #[test]
    fn full_colour_is_the_default() {
        assert_eq!(parse(&["10.0.0.5"]).unwrap().colours, 32);
    }

    #[test]
    fn a_lower_depth_can_be_asked_for() {
        assert_eq!(parse(&["10.0.0.5", "--colours", "16"]).unwrap().colours, 16);
        assert_eq!(parse(&["10.0.0.5", "--colours", "8"]).unwrap().colours, 8);
    }

    #[test]
    fn the_american_spelling_works_too() {
        assert_eq!(parse(&["10.0.0.5", "--colors", "8"]).unwrap().colours, 8);
    }

    #[test]
    fn a_depth_we_cannot_decode_is_rejected() {
        let err = parse(&["10.0.0.5", "--colours", "24"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("invalid choice: 24 (choose from 32, 16, 8)"), "{err}");
    }

    // --- which remote screen is streamed (the _screen cases are in app.rs)

    #[test]
    fn no_remote_screen_choice_by_default() {
        assert_eq!(parse(&["10.0.0.5"]).unwrap().remote_screen, None);
    }

    #[test]
    fn a_remote_screen_choice_is_parsed() {
        assert_eq!(parse(&["10.0.0.5", "--remote-screen", "left"]).unwrap().remote_screen.as_deref(), Some(LEFT));
    }

    #[test]
    fn an_exact_remote_desktop_geometry_is_accepted() {
        let args = parse(&["10.0.0.5", "--remote-screen", "4480x1440"]).unwrap();
        assert_eq!(args.remote_screen.as_deref(), Some("4480x1440+0+0"));
    }

    #[test]
    fn a_malformed_remote_screen_is_a_usage_error() {
        assert_eq!(parse(&["10.0.0.5", "--remote-screen", "wide"]).unwrap_err().exit_code(), 2);
    }

    // --- the rest of the command line

    #[test]
    fn every_flag_parses() {
        let args = parse(&[
            "h::2",
            "-p",
            "5999",
            "--password",
            "pw",
            "--tls-fingerprint",
            "ab:cd",
            "--tls-ca",
            "/etc/ca.pem",
            "--tls-insecure",
        ])
        .unwrap();
        assert_eq!(args.host.as_deref(), Some("h::2"));
        assert_eq!(args.port, Some(5999));
        assert_eq!(args.password.as_deref(), Some("pw"));
        assert_eq!(args.tls_fingerprint.as_deref(), Some("ab:cd"));
        assert_eq!(args.tls_ca, Some(PathBuf::from("/etc/ca.pem")));
        assert!(args.tls_insecure);
        assert!(!args.install && !args.uninstall && args.prefix.is_none());

        let bare = parse(&[]).unwrap();
        assert_eq!(bare.host, None);
        assert_eq!(bare.port, None);
        assert!(!bare.tls_insecure);
    }

    #[test]
    fn launcher_flags_parse_and_exclude_each_other() {
        let args = parse(&["--install", "--prefix", "/tmp/share"]).unwrap();
        assert!(args.install && !args.uninstall);
        assert_eq!(args.prefix, Some(PathBuf::from("/tmp/share")));
        assert!(parse(&["--uninstall"]).unwrap().uninstall);
        assert_eq!(parse(&["--install", "--uninstall"]).unwrap_err().exit_code(), 2);
        // --prefix only means something to the launcher.
        assert_eq!(parse(&["--prefix", "/tmp/share"]).unwrap_err().exit_code(), 2);
    }

    #[test]
    fn help_texts_are_python_s() {
        let help = Args::command().render_long_help().to_string();
        for text in [
            "Connect to a VNC server and show the remote desktop.",
            "server address; host, host:port, or host::display",
            "port (default 5900)",
            "visible to other users via ps; prefer $VNC_PASSWORD or the dialog",
            "TLS (used when the server offers VeNCrypt)",
            "trust only this certificate, as a SHA-256 hex digest",
            "validate the certificate against this CA",
            "encrypt but do not verify the certificate at all",
            "bits per pixel: 32 (default), 16 or 8. Lower depths cut bandwidth sharply at the cost of banding",
            "which screen a multi-monitor remote streams, for a krfb that moves the pointer too far: single \
             (default), left or right of two matching screens, or the whole desktop as WxH+X+Y with the \
             streamed screen's position. Remembered per host",
            "With no host, or with no password available, a connection dialog opens. Passing both a host and \
             a password (flag or $VNC_PASSWORD) connects directly, for scripting.",
            "--colors",
        ] {
            let flat: String = help.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat.contains(text), "missing {text:?} in:\n{help}");
        }
        Args::command().debug_assert();
    }

    // --- error sentences

    fn said(e: ClientError) -> String {
        describe_error(&e, "10.0.0.5", 5900)
    }

    #[test]
    fn error_sentences_match_python() {
        use crate::protocol::pipeline::PipelineError;
        let cases = [
            (ClientError::AuthRejected(None), "Authentication rejected by 10.0.0.5:5900: check the password."),
            (
                ClientError::AuthRejected(Some("too many attempts".into())),
                "Authentication rejected by 10.0.0.5:5900: check the password.",
            ),
            (ClientError::Refused, "Connection refused by 10.0.0.5:5900: is a VNC server listening?"),
            (
                ClientError::Timeout("the server stopped answering".into()),
                "10.0.0.5:5900: the server stopped answering",
            ),
            (ClientError::Timeout(String::new()), "Connection to 10.0.0.5:5900 timed out."),
            (
                ClientError::TlsTrust("certificate declined".into()),
                "TLS to 10.0.0.5:5900 not established: certificate declined",
            ),
            (
                ClientError::Unsupported("TLS is not available".into()),
                "Cannot authenticate to 10.0.0.5:5900: TLS is not available",
            ),
            (
                ClientError::NotVnc,
                "10.0.0.5:5900 answered, but not with the RFB protocol (VNC is usually on 5900).",
            ),
            (ClientError::PasswordRequired, "10.0.0.5:5900 requires a password, and none was given."),
            (
                ClientError::Protocol(ProtocolError::UnknownEncoding(7)),
                "10.0.0.5:5900 sent framebuffer encoding 7, which this client cannot decode (it handles Raw, \
                 ZLib and CopyRect).",
            ),
            (
                ClientError::Protocol(ProtocolError::RectOutOfBounds),
                "Could not connect to 10.0.0.5:5900: server sent a rectangle outside the screen",
            ),
            (
                ClientError::ConnectionClosed,
                "Could not connect to 10.0.0.5:5900: the server closed the connection",
            ),
            (
                ClientError::Pipeline(PipelineError::FirstFrameTimeout),
                &format!("Could not connect to 10.0.0.5:5900: {}", PipelineError::FirstFrameTimeout),
            ),
        ];
        for (e, sentence) in cases {
            assert_eq!(said(e), sentence);
        }
    }

    #[test]
    fn errors_name_an_ipv6_target_as_given() {
        assert_eq!(
            describe_error(&ClientError::Refused, "fd7a::1", 5901),
            "Connection refused by fd7a::1:5901: is a VNC server listening?"
        );
    }
}
